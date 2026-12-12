"""Shared paths and fixtures for the Python tests."""

import pickle
from pathlib import Path

import pytest

PROJECT_ROOT = Path(__file__).parent.parent
EXAMPLE_DIR = PROJECT_ROOT / "example"
EXAMPLE_TR0 = EXAMPLE_DIR / "PinToPinSim.tr0"

# (file, scale name, analysis, format, rows of the first table, tables)
FORMATS = [
    ("test_9601.tr0", "TIME", "transient", "hspice-9601-binary", 2605, 1),
    ("test_2001.tr0", "TIME", "transient", "hspice-2001-binary", 2605, 1),
    ("test_9601.ac0", "HERTZ", "ac", "hspice-9601-binary", 41, 1),
    ("test_9601.sw0", "r1", "dc", "hspice-9601-binary", 10, 1),
    ("test_2013.sw0", "VOLTS", "dc", "hspice-2013-binary", 9, 3),
    ("test_ascii_2001.sw0", "VOLTS", "dc", "hspice-2001-ascii", 9, 3),
]

# (file, reference pickle, rtol, atol)
REFERENCES = [
    ("test_9601.tr0", "data_dict_9601.pickle", 1e-6, 0.0),
    ("test_2001.tr0", "data_dict_tr_2001.pickle", 1e-12, 0.0),
    ("test_9601.sw0", "data_dict_sw_9601.pickle", 1e-6, 0.0),
]


def example(name):
    return str(EXAMPLE_DIR / name)


def load_pickle(name):
    with open(EXAMPLE_DIR / name, "rb") as handle:
        return pickle.load(handle)


@pytest.fixture
def example_tr0():
    assert EXAMPLE_TR0.exists(), f"missing {EXAMPLE_TR0}"
    return str(EXAMPLE_TR0)
