"""Conversion between HSPICE and SPICE3 raw."""

import numpy as np
import pytest

import hspice_tr0_parser as hs
from tests.conftest import example


@pytest.mark.parametrize("name", ["test_9601.tr0", "test_2001.tr0", "test_9601.ac0", "test_9601.sw0"])
def test_hspice_to_raw_and_back(tmp_path, name):
    original = hs.read(example(name), dtype="float64")
    raw = tmp_path / "out.raw"
    assert hs.convert(example(name), raw) is None
    f = hs.open(raw)
    assert f.format == "spice3-binary"
    assert f.analysis == original.analysis
    from_raw = f.read()
    for key in original.names:
        np.testing.assert_allclose(from_raw[key], original[key], rtol=1e-7)

    back = tmp_path / ("back." + name.split(".")[1])
    hs.convert(raw, back, post_version="2001")
    round_trip = hs.read(back)
    for key in original.names[1:]:
        np.testing.assert_allclose(round_trip[key], original[key], rtol=1e-7)


def test_sweeps_become_raw_plots(tmp_path):
    raw = tmp_path / "sweep.raw"
    hs.convert(example("test_2013.sw0"), raw)
    f = hs.open(raw)
    assert f.table_count == 3
    assert [len(table) for table in f.read().tables] == [9, 9, 9]


def test_hspice_copy_keeps_sweeps(tmp_path):
    out = tmp_path / "copy.sw0"
    hs.convert(example("test_2013.sw0"), out, post_version=2013)
    assert hs.read(out).sweep_values == [0.0, 1.0, 2.0]


def test_failed_conversion_leaves_nothing(tmp_path):
    out = tmp_path / "wrong.tr0"
    with pytest.raises(hs.HspiceError):
        hs.convert(example("test_9601.ac0"), out)
    assert not out.exists()
    assert list(tmp_path.iterdir()) == []
    with pytest.raises(ValueError):
        hs.convert(example("test_9601.tr0"), tmp_path / "x.tr0", post_version="1999")
