"""Streaming: chunk sizes, sweeps, selections, windows, and errors."""

import numpy as np
import pytest

import hspice_tr0_parser as hs
from tests.conftest import example


def test_chunks_have_exact_size_and_cover_the_file(example_tr0):
    f = hs.open(example_tr0)
    full = f.read()
    chunks = list(f.stream(chunk_rows=1000))
    assert all(len(chunk) == 1000 for chunk in chunks[:-1])
    assert 0 < len(chunks[-1]) <= 1000
    assert [chunk.index for chunk in chunks] == list(range(len(chunks)))
    assert [chunk.first_row for chunk in chunks] == [1000 * i for i in range(len(chunks))]
    name = f.signal_names[5]
    np.testing.assert_array_equal(np.concatenate([chunk[name] for chunk in chunks]), full[name])
    first = chunks[0]
    assert first.scale_range == (float(first.scale[0]), float(first.scale[-1]))


@pytest.mark.parametrize("name", ["test_2013.sw0", "test_ascii_2001.sw0"])
def test_chunks_never_mix_tables(name):
    rows = {}
    for chunk in hs.open(example(name)).stream(chunk_rows=4, signals=["v(in"]):
        assert chunk.sweep_value == float(chunk.table)
        assert chunk.keys() == ["VOLTS", "v(in"]
        assert chunk.first_row == rows.get(chunk.table, 0)
        rows[chunk.table] = rows.get(chunk.table, 0) + len(chunk)
    assert rows == {0: 9, 1: 9, 2: 9}


def test_unswept_chunks_have_no_sweep_value():
    chunk = next(hs.open(example("test_9601.tr0")).stream())
    assert chunk.table == 0
    assert chunk.sweep_value is None
    assert len(chunk) == 2605


def test_stream_window_and_dtype(example_tr0):
    f = hs.open(example_tr0)
    time = f["TIME"]
    t0, t1 = time[100], time[5000]
    chunks = list(f.stream(t0=t0, t1=t1, chunk_rows=777, dtype="float64"))
    assert sum(len(chunk) for chunk in chunks) == 4901
    assert chunks[0].scale.dtype == np.float64
    assert chunks[0].scale[0] == t0


def test_chunk_to_dict():
    chunk = next(hs.open(example("test_9601.ac0")).stream(signals=["v(vo"]))
    data = chunk.to_dict()
    assert list(data) == ["HERTZ", "v(vo"]
    assert data["v(vo"].dtype == np.complex64


def test_stream_errors():
    f = hs.open(example("test_9601.tr0"))
    with pytest.raises(hs.SignalNotFoundError):
        f.stream(signals=["v(missing)"])
    with pytest.raises(ValueError):
        f.stream(chunk_rows=0)
    data = open(example("test_9601.tr0"), "rb").read()
    cut = hs.from_bytes(data[: len(data) // 2])
    with pytest.raises(hs.TruncatedError):
        list(cut.stream(strict=True))
    assert sum(len(chunk) for chunk in cut.stream()) == len(cut.read())
