"""
Tests for HSPICE POST_VERSION 2013 binary and ASCII (POST=2) files.

Both fixtures come from the same DC simulation (three vbias sweep points,
nine v(in) steps each).
"""

import numpy as np
import pytest

from tests.conftest import EXAMPLE_DIR

BINARY_2013 = EXAMPLE_DIR / "test_2013.sw0"
ASCII_2001 = EXAMPLE_DIR / "test_ascii_2001.sw0"
NAMES = ["VOLTS", "v(0", "v(bias", "v(in", "i(vbias", "i(vin"]


@pytest.mark.parametrize("path", [BINARY_2013, ASCII_2001], ids=["2013", "ascii"])
def test_reads_all_sweep_tables(path):
    from hspicetr0parser import read

    result = read(str(path))
    assert result.var_names() == NAMES
    assert result.sweep_param == "0:vbias"
    assert [table.sweep_value for table in result.tables] == [0.0, 1.0, 2.0]
    for table in result.tables:
        np.testing.assert_allclose(table.get("v(in"), np.arange(9) * 0.5)


def test_ascii_matches_binary_2013():
    from hspicetr0parser import read

    ascii_result = read(str(ASCII_2001))
    binary_result = read(str(BINARY_2013))
    for ascii_table, binary_table in zip(ascii_result.tables, binary_result.tables):
        for name in NAMES:
            np.testing.assert_allclose(
                ascii_table.get(name), binary_table.get(name), rtol=1e-6, atol=1e-9
            )


@pytest.mark.parametrize("path", [BINARY_2013, ASCII_2001], ids=["2013", "ascii"])
def test_stream_reports_sweep_of_each_chunk(path):
    from hspicetr0parser import stream

    points = {}
    for chunk in stream(str(path), chunk_size=4, signals=["v(in"]):
        assert chunk["sweep_value"] == float(chunk["sweep_index"])
        assert sorted(chunk["data"]) == ["VOLTS", "v(in"]
        points[chunk["sweep_index"]] = points.get(chunk["sweep_index"], 0) + len(
            chunk["data"]["VOLTS"]
        )
    assert points == {0: 9, 1: 9, 2: 9}


def test_unswept_stream_has_no_sweep_value():
    from hspicetr0parser import stream

    chunk = next(iter(stream(str(EXAMPLE_DIR / "test_9601.tr0"))))
    assert chunk["sweep_index"] == 0
    assert chunk["sweep_value"] is None
