"""Values compared with reference data produced by an independent reader."""

import numpy as np
import pytest

import hspice_tr0_parser as hs
from tests.conftest import REFERENCES, example, load_pickle


def reference_key(name):
    return name.replace("(", "_").rstrip(")")


@pytest.mark.parametrize("name,pickle_name,rtol,atol", REFERENCES, ids=[r[0] for r in REFERENCES])
def test_every_column_matches_reference(name, pickle_name, rtol, atol):
    wf = hs.read(example(name), dtype="float64")
    reference = load_pickle(pickle_name)
    assert [reference_key(key) for key in wf.names] == list(reference)
    for key in wf.names:
        expected = np.asarray(reference[reference_key(key)][0])
        np.testing.assert_allclose(wf[key], expected, rtol=rtol, atol=atol, err_msg=key)


def test_ac_names_match_reference():
    wf = hs.read(example("test_9601.ac0"))
    reference = load_pickle("data_dict_ac_9601.pickle")
    assert [reference_key(key) for key in wf.names] == list(reference)
