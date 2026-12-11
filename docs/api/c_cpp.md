# C / C++ API (`hspice-ffi`)

Header: [`include/hspice_tr0_parser.h`](../../include/hspice_tr0_parser.h). Library: `libhspicetr0parser` (`.a`, `.so`, `.dylib`, or `hspicetr0parser.dll`).

```bash
cargo build -p hspice-ffi --release
cc -Iinclude app.c target/release/libhspicetr0parser.a -lpthread -ldl -lm -o app      # Linux
cc -Iinclude app.c target/release/libhspicetr0parser.a -framework CoreFoundation -o app  # macOS
```

## Conventions

- Every fallible call returns `hspice_status`. `HSPICE_OK` is 0. On failure, `hspice_last_error()` describes the error for the calling thread.
- Column 0 is the scale. Column ids and table numbers are `size_t`, and rows and counts are `uint64_t`.
- The caller owns the buffers. If a buffer is too small, the call returns `HSPICE_ERR_BUFFER` and sets `*written` to the size needed.
- Strings returned by accessors remain valid until the handle is closed.
- A file handle may be used from several threads at once, but a stream handle may not. Closing a handle while another thread uses it is undefined.

| Status | Meaning |
|---|---|
| `HSPICE_ERR_IO` | The file could not be read or written |
| `HSPICE_ERR_FORMAT` | The data is invalid or cannot be represented |
| `HSPICE_ERR_TRUNCATED` | The data ends inside a table (strict reads only) |
| `HSPICE_ERR_NOT_FOUND` | No signal has that name |
| `HSPICE_ERR_ARG` | An argument is null, out of range, or of the wrong kind (for example, a real read of a complex column) |
| `HSPICE_ERR_BUFFER` | The buffer is too small |
| `HSPICE_ERR_INTERNAL` | A bug. Close the handle |

## Example

```c
#include <stdio.h>
#include <stdlib.h>
#include "hspice_tr0_parser.h"

int main(void) {
    hspice_file* file;
    if (hspice_open("sim.tr0", &file) != HSPICE_OK) {
        fprintf(stderr, "open: %s\n", hspice_last_error());
        return 1;
    }
    printf("%s, %s, %zu columns, %zu tables\n", hspice_format(file), hspice_analysis(file),
           hspice_column_count(file), hspice_table_count(file));

    size_t id;
    if (hspice_resolve(file, "v(out)", &id) != HSPICE_OK) {   /* "V(OUT)" also matches "v(out" */
        fprintf(stderr, "%s\n", hspice_last_error());
        hspice_close(file);
        return 1;
    }

    /* Whole column */
    uint64_t rows, written;
    hspice_row_count(file, 0, &rows);
    double* values = malloc(rows * sizeof(double));
    hspice_read_f64(file, 0, id, 0, UINT64_MAX, values, rows, &written);

    /* Time window: find the rows, then read only those */
    uint64_t start, count;
    hspice_find_rows(file, 0, 1e-9, 2e-9, &start, &count);
    hspice_read_f64(file, 0, id, start, count, values, rows, &written);

    free(values);
    hspice_close(file);
    return 0;
}
```

## Functions

### Files and metadata

| Function | Description |
|---|---|
| `hspice_open(path, &file)` / `hspice_open_bytes(data, len, &file)` | Open a file and parse only the header. The format is detected from the content |
| `hspice_close(file)` | Close the handle. Streams opened from it remain usable |
| `hspice_title`, `hspice_date`, `hspice_analysis`, `hspice_format`, `hspice_sweep_name` | Strings. `hspice_sweep_name` returns NULL when there is no sweep |
| `hspice_column_count`, `hspice_table_count` | Counts |
| `hspice_column(file, id, &name, &kind, &complex)` | Column info. Each output may be NULL |
| `hspice_resolve(file, name, &id)` | Look up a column by name |
| `hspice_row_count(file, table, &rows)` | Exact row count, from the index or by decoding the scale |
| `hspice_sweep_value(file, table, &value, &has_value)` | Sweep value of a table |
| `hspice_find_rows(file, table, t0, t1, &start, &count)` | Rows whose scale lies in `[t0, t1]` |

### Values

| Function | Output |
|---|---|
| `hspice_read_f64(file, table, id, start, count, out, capacity, &written)` | A real column as `double`. Pass `count = UINT64_MAX` to read to the end |
| `hspice_read_f32(...)` | A real column as `float`. 64-bit data is rounded |
| `hspice_read_c64(...)` | A complex column as interleaved `(re, im)` doubles. `capacity` and `written` count rows |

### Streaming

```c
hspice_stream* stream;
size_t ids[] = { id };
hspice_stream_open(file, ids, 1, SIZE_MAX /* all tables */, 100000, &stream);
int has;
while (hspice_stream_next(stream, &has) == HSPICE_OK && has) {
    hspice_chunk_info info;
    hspice_chunk_info_get(stream, &info);       /* rows, table, first_row, sweep_value */
    const double* data; uint64_t n;
    hspice_chunk_values(stream, id, &data, &n);  /* borrowed until the next call */
    hspice_chunk_values(stream, 0, &data, &n);   /* the scale is always included */
}
hspice_stream_close(stream);
```

A stream yields 64-bit values. A complex column yields `2 * rows` interleaved doubles. Pass `id_count = 0` to stream every column.

### Other

| Function | Description |
|---|---|
| `hspice_convert(input, output, post_version)` | Convert between HSPICE and SPICE3 raw by streaming. `post_version` is 9601, 2001, or 2013 |
| `hspice_init_logging(level)` | Send diagnostics to stderr |
| `hspice_version()` | For example `"2.0.0"` |
