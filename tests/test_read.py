"""Opening files, metadata, reading, selections, and errors."""

import numpy as np
import pytest

import hspice_tr0_parser as hs
from tests.conftest import FORMATS, example


@pytest.mark.parametrize("name,scale,analysis,fmt,rows,tables", FORMATS, ids=[f[0] for f in FORMATS])
def test_metadata_without_decoding(name, scale, analysis, fmt, rows, tables):
    f = hs.open(example(name))
    assert f.scale_name == scale
    assert f.analysis == analysis
    assert f.format == fmt
    assert f.table_count == tables
    assert f.names[0] == scale
    assert f.names[1:] == f.signal_names
    assert f.path == example(name)
    if tables == 1 and "ascii" not in fmt:
        assert f.row_count() == rows


@pytest.mark.parametrize("name,scale,analysis,fmt,rows,tables", FORMATS, ids=[f[0] for f in FORMATS])
def test_read_everything(name, scale, analysis, fmt, rows, tables):
    wf = hs.read(example(name))
    assert len(wf.tables) == tables
    assert len(wf) == rows
    assert wf.keys() == wf.names
    for table in wf.tables:
        lengths = {len(table[key]) for key in table.keys()}
        assert lengths == {len(table)}
        assert np.isrealobj(table.scale)
        for key in table.keys():
            assert np.all(np.isfinite(table[key]))


def test_native_precision_and_float64():
    f = hs.open(example("test_9601.ac0"))
    native = f.read()
    assert native["HERTZ"].dtype == np.float32
    assert native["v(vo"].dtype == np.complex64
    wide = f.read(dtype="float64")
    assert wide["HERTZ"].dtype == np.float64
    assert wide["v(vo"].dtype == np.complex128
    np.testing.assert_array_equal(wide["v(vo"], native["v(vo"].astype(np.complex128))
    assert f.read(dtype=np.float64)["HERTZ"].dtype == np.float64
    with pytest.raises(ValueError):
        f.read(dtype="int8")


def test_2013_keeps_f64_scale_and_f32_signals():
    wf = hs.read(example("test_2013.sw0"))
    assert wf["VOLTS"].dtype == np.float64
    assert wf["v(in"].dtype == np.float32


def test_names_resolve_leniently():
    f = hs.open(example("test_9601.tr0"))
    np.testing.assert_array_equal(f["v(vo"], f["V(VO)"])
    assert "v(vo)" in f
    assert "v(nothing)" not in f


def test_signal_selection_reads_only_those_columns(example_tr0):
    f = hs.open(example_tr0)
    name = f.signal_names[6]
    wf = f.read(signals=[name])
    assert wf.keys() == [f.scale_name, name]
    np.testing.assert_array_equal(wf[name], f[name])
    assert wf.get(f.signal_names[0]) is None
    with pytest.raises(KeyError):
        wf[f.signal_names[0]]


def test_time_window_matches_filtered_full_read(example_tr0):
    f = hs.open(example_tr0)
    full = f.read()
    time = full["TIME"]
    t0, t1 = time[len(time) // 4], time[len(time) // 2]
    mask = (time >= t0) & (time <= t1)
    window = f.read(t0=t0, t1=t1)
    assert len(window) == mask.sum()
    name = f.signal_names[3]
    np.testing.assert_array_equal(window[name], full[name][mask])
    np.testing.assert_array_equal(f.signal(name, t0=t0, t1=t1), full[name][mask])
    only_start = f.read(t0=t1)
    assert len(only_start) == (time >= t1).sum()


def test_row_window_and_table_selection():
    f = hs.open(example("test_2013.sw0"))
    second = f.read(table=1)
    assert second.sweep_values == [1.0]
    rows = f.read(rows=(2, 5))
    assert [len(table) for table in rows.tables] == [3, 3, 3]
    np.testing.assert_array_equal(rows.tables[2]["VOLTS"], [1.0, 1.5, 2.0])
    with pytest.raises(ValueError):
        f.read(table=3)
    with pytest.raises(ValueError):
        f.read(rows=(5, 2))


def test_threads_do_not_change_results(example_tr0):
    f = hs.open(example_tr0)
    one = f.read(threads=1)
    many = f.read(threads=4)
    for name in one.keys():
        np.testing.assert_array_equal(one[name], many[name])


def test_from_bytes_and_context_manager():
    data = open(example("test_ascii_2001.sw0"), "rb").read()
    f = hs.from_bytes(data)
    assert f.path is None
    assert f.table_count == 3
    with hs.open(example("test_9601.tr0")) as g:
        assert len(g.read()) == 2605


def test_errors_are_typed(tmp_path):
    with pytest.raises(hs.HspiceIOError) as info:
        hs.open(tmp_path / "missing.tr0")
    assert isinstance(info.value, OSError)
    assert isinstance(info.value, hs.HspiceError)

    empty = tmp_path / "empty.tr0"
    empty.write_bytes(b"")
    with pytest.raises(hs.FormatError):
        hs.open(empty)
    with pytest.raises(ValueError):
        hs.from_bytes(b"\x89PNG not a waveform")

    f = hs.open(example("test_9601.tr0"))
    with pytest.raises(hs.SignalNotFoundError):
        f["v(missing)"]
    with pytest.raises(KeyError):
        f.read(signals=["v(missing)"])


def test_truncated_data_keeps_complete_rows_unless_strict():
    data = open(example("test_9601.tr0"), "rb").read()
    f = hs.from_bytes(data[: len(data) * 3 // 5])
    full = hs.read(example("test_9601.tr0"))
    partial = f.read()
    assert 0 < len(partial) < len(full)
    np.testing.assert_array_equal(partial["v(vo"], full["v(vo"][: len(partial)])
    with pytest.raises(hs.TruncatedError):
        f.read(strict=True)


def test_reprs():
    f = hs.open(example("test_2013.sw0"))
    assert "hspice-2013-binary" in repr(f)
    wf = f.read()
    assert "tables=3" in repr(wf)
    assert "rows=9" in repr(wf.tables[0])
