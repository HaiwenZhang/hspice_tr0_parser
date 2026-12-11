# Java (JNA)

The `java/` directory wraps the C API ([c_cpp.md](c_cpp.md)) with [JNA](https://github.com/java-native-access/jna). The main class is `com.hspice.HspiceFile`.

## Setup

1. Build or download the shared library (`libhspicetr0parser.so`, `.dylib`, or `hspicetr0parser.dll`):

   ```bash
   cargo build -p hspice-ffi --release
   ```

2. Build the wrapper: `cd java && mvn package`.
3. Make the library visible to JNA with `-Djna.library.path=/path/to/lib`, or put it on the system library path.

## Usage

```java
import com.hspice.HspiceException;
import com.hspice.HspiceFile;
import com.hspice.HspiceLibrary;

try (HspiceFile file = HspiceFile.open("sim.tr0")) {
    System.out.println(file.format() + " " + file.analysis());
    System.out.println(file.columnNames());          // scale first

    long id = file.resolve("v(out)");                // "V(OUT)" also matches "v(out"
    double[] time = file.readDoubles(0, 0);
    double[] vout = file.readDoubles(0, id);

    long[] window = file.findRows(0, 1e-9, 2e-9);    // {start, count}
    double[] part = file.readDoubles(0, id, window[0], window[1]);

    if (file.isComplex(id)) {
        double[] interleaved = file.readComplex(0, id);   // re, im, re, im, ...
    }

    // Bounded memory: chunks of 100 000 rows
    file.stream(new long[] {id}, 100_000, chunk -> {
        double[] scale = chunk.values(0);
        double[] values = chunk.values(id);
        System.out.println(chunk.table + " " + chunk.firstRow + " " + chunk.rows);
    });
} catch (HspiceException e) {
    if (e.status() == HspiceLibrary.HSPICE_ERR_NOT_FOUND) { /* unknown signal */ }
    System.err.println(e.getMessage());
}

HspiceFile.convert("sim.tr0", "sim.raw", 9601);
```

## `HspiceFile`

| Method | Description |
|---|---|
| `open(path)`, `fromBytes(byte[])` | Open a file; only the header is parsed |
| `title()`, `date()`, `analysis()`, `format()`, `sweepName()` | Metadata |
| `columnCount()`, `tableCount()`, `columnName(id)`, `columnNames()`, `isComplex(id)` | Columns (column 0 is the scale) |
| `resolve(name)` | Column id for a name |
| `rowCount(table)`, `sweepValue(table)`, `findRows(table, t0, t1)` | Table information |
| `readDoubles(table, id[, start, count])`, `readFloats(table, id)`, `readComplex(table, id)` | Values |
| `stream(ids, chunkRows, consumer)` | Streaming. An empty `ids` streams all columns |
| `convert(input, output, postVersion)`, `version()` | Static helpers |
| `close()` | Release the native handle (`AutoCloseable`) |

Errors are thrown as `HspiceException`. `status()` returns one of the `HspiceLibrary.HSPICE_ERR_*` codes. A file may be shared across threads. A stream callback runs on the calling thread.
