/**
 * hspice_tr0_parser 2.0 - C API
 *
 * Reads HSPICE binary/ASCII post files (.trN, .acN, .swN) and SPICE3/ngspice
 * raw files, and converts between them.
 *
 * Link with libhspicetr0parser (static or shared).
 *
 * Conventions
 *   - Every fallible function returns hspice_status. On failure,
 *     hspice_last_error() describes the error on the calling thread.
 *   - Column 0 is the scale (time, frequency, or swept variable); signals
 *     follow. Column ids are size_t, row numbers and counts uint64_t.
 *   - Callers own the buffers that receive values. When a buffer is too
 *     small, HSPICE_ERR_BUFFER is returned and *written holds the size needed.
 *   - Strings returned by accessors stay valid until the handle is closed.
 *
 * Example
 *
 *   hspice_file* file;
 *   if (hspice_open("sim.tr0", &file) != HSPICE_OK) {
 *       fprintf(stderr, "%s\n", hspice_last_error());
 *       return 1;
 *   }
 *   size_t id;
 *   uint64_t rows, written;
 *   hspice_resolve(file, "v(out)", &id);
 *   hspice_row_count(file, 0, &rows);
 *   double* values = malloc(rows * sizeof(double));
 *   hspice_read_f64(file, 0, id, 0, UINT64_MAX, values, rows, &written);
 *   free(values);
 *   hspice_close(file);
 */

#ifndef HSPICE_TR0_PARSER_H
#define HSPICE_TR0_PARSER_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ========================================================================== */
/* Status and errors                                                          */
/* ========================================================================== */

typedef enum hspice_status {
    HSPICE_OK = 0,
    HSPICE_ERR_IO = 1,        /* the file could not be read or written */
    HSPICE_ERR_FORMAT = 2,    /* not a valid waveform, or not representable */
    HSPICE_ERR_TRUNCATED = 3, /* data ends inside a table (strict reads) */
    HSPICE_ERR_NOT_FOUND = 4, /* no signal matches the name */
    HSPICE_ERR_ARG = 5,       /* null, out-of-range, or wrong-kind argument */
    HSPICE_ERR_BUFFER = 6,    /* buffer too small; *written holds the size needed */
    HSPICE_ERR_INTERNAL = 7   /* internal error (a bug) */
} hspice_status;

/** Description of the last failure on this thread; never NULL. */
const char* hspice_last_error(void);

/** Library version, for example "2.0.0". */
const char* hspice_version(void);

/** Sends diagnostics to stderr at level "trace" ... "error" (first call only). */
hspice_status hspice_init_logging(const char* level);

/* ========================================================================== */
/* Files                                                                      */
/* ========================================================================== */

typedef struct hspice_file hspice_file;

/** Opens a file, reading only its header. Close with hspice_close. */
hspice_status hspice_open(const char* path, hspice_file** out);

/** Parses waveform data held in memory (the bytes are copied). */
hspice_status hspice_open_bytes(const uint8_t* data, size_t len, hspice_file** out);

/** Closes a file; NULL is ignored. Streams opened from it stay usable. */
void hspice_close(hspice_file* file);

const char* hspice_title(const hspice_file* file);
const char* hspice_date(const hspice_file* file);
/** "transient", "ac", "dc", "op", "noise", or "unknown". */
const char* hspice_analysis(const hspice_file* file);
/** For example "hspice-9601-binary", "hspice-2001-ascii", "spice3-binary". */
const char* hspice_format(const hspice_file* file);
/** Sweep parameter name, or NULL when the file has no sweep. */
const char* hspice_sweep_name(const hspice_file* file);

/** Number of columns, scale included. */
size_t hspice_column_count(const hspice_file* file);
/** Number of tables (sweep points or raw plots). */
size_t hspice_table_count(const hspice_file* file);

typedef enum hspice_kind {
    HSPICE_KIND_TIME = 0,
    HSPICE_KIND_FREQUENCY = 1,
    HSPICE_KIND_VOLTAGE = 2,
    HSPICE_KIND_CURRENT = 3,
    HSPICE_KIND_OTHER = 4
} hspice_kind;

/** Name, kind, and complexity (0 or 1) of a column; outputs may be NULL. */
hspice_status hspice_column(const hspice_file* file, size_t id, const char** name,
                            hspice_kind* kind, int* complex);

/** Finds a column by name: exact first, then ignoring case and a trailing ')'. */
hspice_status hspice_resolve(const hspice_file* file, const char* name, size_t* id);

/** Exact rows of a table (from the record index, or by decoding the scale). */
hspice_status hspice_row_count(const hspice_file* file, size_t table, uint64_t* rows);

/** Sweep value of a table; *has_value is 0 when the file has no sweep. */
hspice_status hspice_sweep_value(const hspice_file* file, size_t table, double* value,
                                 int* has_value);

/** Rows of a table whose scale lies in [t0, t1]: first row and count. */
hspice_status hspice_find_rows(const hspice_file* file, size_t table, double t0, double t1,
                               uint64_t* start, uint64_t* count);

/* ========================================================================== */
/* Reading values                                                             */
/* ========================================================================== */

/**
 * Reads up to `count` rows of real column `id` of `table`, starting at row
 * `start` (count = UINT64_MAX reads to the end). `capacity` is the size of
 * `out` in values; *written receives the rows read (or needed).
 */
hspice_status hspice_read_f64(const hspice_file* file, size_t table, size_t id, uint64_t start,
                              uint64_t count, double* out, uint64_t capacity, uint64_t* written);

/** As hspice_read_f64, as floats (64-bit data is rounded). */
hspice_status hspice_read_f32(const hspice_file* file, size_t table, size_t id, uint64_t start,
                              uint64_t count, float* out, uint64_t capacity, uint64_t* written);

/** As hspice_read_f64 for a complex column: `out` holds 2 * capacity doubles
 *  (re, im per row); capacity and *written count rows. */
hspice_status hspice_read_c64(const hspice_file* file, size_t table, size_t id, uint64_t start,
                              uint64_t count, double* out, uint64_t capacity, uint64_t* written);

/* ========================================================================== */
/* Streaming                                                                  */
/* ========================================================================== */

typedef struct hspice_stream hspice_stream;

typedef struct hspice_chunk_info {
    uint64_t rows;      /* rows in the chunk */
    size_t table;       /* table the rows belong to */
    uint64_t first_row; /* row number of the first row within its table */
    double sweep_value; /* sweep value of the table, or NaN */
} hspice_chunk_info;

/**
 * Streams columns ids[0..id_count) (all columns when id_count is 0; the scale
 * is always included) of `table` (all tables when table is SIZE_MAX),
 * chunk_rows rows at a time.
 */
hspice_status hspice_stream_open(const hspice_file* file, const size_t* ids, size_t id_count,
                                 size_t table, uint64_t chunk_rows, hspice_stream** out);

/** Advances to the next chunk; *has_chunk is 0 at the end. */
hspice_status hspice_stream_next(hspice_stream* stream, int* has_chunk);

/** Describes the current chunk. */
hspice_status hspice_chunk_info_get(const hspice_stream* stream, hspice_chunk_info* info);

/**
 * Borrows column `id` of the current chunk as doubles: `rows` values, or
 * 2 * rows interleaved (re, im) for a complex column. Valid until the next
 * hspice_stream_next or hspice_stream_close.
 */
hspice_status hspice_chunk_values(const hspice_stream* stream, size_t id, const double** values,
                                  uint64_t* rows);

/** Closes a stream; NULL is ignored. */
void hspice_stream_close(hspice_stream* stream);

/* ========================================================================== */
/* Conversion                                                                 */
/* ========================================================================== */

/**
 * Converts between HSPICE and SPICE3 raw; the output extension (.raw, or
 * .trN/.acN/.swN) selects the format. post_version is 9601, 2001, or 2013.
 * Streams the data; nothing is left at `output` on failure.
 */
hspice_status hspice_convert(const char* input, const char* output, int post_version);

#ifdef __cplusplus
}
#endif

#endif /* HSPICE_TR0_PARSER_H */
