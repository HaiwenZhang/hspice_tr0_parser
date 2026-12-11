"""Fast reader and writer for HSPICE and SPICE3 waveform files.

>>> import hspice_tr0_parser as hs
>>> f = hs.open("sim.tr0")              # reads only the header
>>> f.signal_names
>>> vout = f["v(out)"]                  # NumPy array at native precision
>>> wf = f.read(signals=["v(out)"], t0=1e-9, t1=2e-9)
>>> for chunk in f.stream(chunk_rows=100_000):
...     chunk.scale, chunk["v(out)"]
>>> hs.convert("sim.tr0", "sim.raw")
"""

from ._core import (
    Chunk,
    ChunkStream,
    FormatError,
    HspiceError,
    HspiceIOError,
    InvalidArgumentError,
    SignalNotFoundError,
    Table,
    TruncatedError,
    Waveform,
    WaveformFile,
    __version__,
    convert,
    from_bytes,
    init_logging,
    open,
    read,
)

__all__ = [
    "Chunk",
    "ChunkStream",
    "FormatError",
    "HspiceError",
    "HspiceIOError",
    "InvalidArgumentError",
    "SignalNotFoundError",
    "Table",
    "TruncatedError",
    "Waveform",
    "WaveformFile",
    "__version__",
    "convert",
    "from_bytes",
    "init_logging",
    "open",
    "read",
]
