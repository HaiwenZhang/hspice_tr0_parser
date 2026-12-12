package com.hspice;

import com.sun.jna.Library;
import com.sun.jna.Native;
import com.sun.jna.Pointer;
import com.sun.jna.Structure;
import com.sun.jna.ptr.DoubleByReference;
import com.sun.jna.ptr.IntByReference;
import com.sun.jna.ptr.LongByReference;
import com.sun.jna.ptr.PointerByReference;

/**
 * JNA mapping of {@code include/hspice_tr0_parser.h}. Prefer {@link HspiceFile}.
 *
 * <p>{@code size_t} is mapped to {@code long}, which matches 64-bit platforms.
 */
public interface HspiceLibrary extends Library {

    HspiceLibrary INSTANCE = Native.load("hspicetr0parser", HspiceLibrary.class);

    int HSPICE_OK = 0;
    int HSPICE_ERR_IO = 1;
    int HSPICE_ERR_FORMAT = 2;
    int HSPICE_ERR_TRUNCATED = 3;
    int HSPICE_ERR_NOT_FOUND = 4;
    int HSPICE_ERR_ARG = 5;
    int HSPICE_ERR_BUFFER = 6;
    int HSPICE_ERR_INTERNAL = 7;

    String hspice_last_error();

    String hspice_version();

    int hspice_init_logging(String level);

    int hspice_open(String path, PointerByReference out);

    int hspice_open_bytes(byte[] data, long len, PointerByReference out);

    void hspice_close(Pointer file);

    String hspice_title(Pointer file);

    String hspice_date(Pointer file);

    String hspice_analysis(Pointer file);

    String hspice_format(Pointer file);

    String hspice_sweep_name(Pointer file);

    long hspice_column_count(Pointer file);

    long hspice_table_count(Pointer file);

    int hspice_column(Pointer file, long id, PointerByReference name, IntByReference kind,
                      IntByReference complex);

    int hspice_resolve(Pointer file, String name, LongByReference id);

    int hspice_row_count(Pointer file, long table, LongByReference rows);

    int hspice_sweep_value(Pointer file, long table, DoubleByReference value, IntByReference hasValue);

    int hspice_find_rows(Pointer file, long table, double t0, double t1, LongByReference start,
                         LongByReference count);

    int hspice_read_f64(Pointer file, long table, long id, long start, long count, double[] out,
                        long capacity, LongByReference written);

    int hspice_read_f32(Pointer file, long table, long id, long start, long count, float[] out,
                        long capacity, LongByReference written);

    int hspice_read_c64(Pointer file, long table, long id, long start, long count, double[] out,
                        long capacity, LongByReference written);

    int hspice_stream_open(Pointer file, long[] ids, long idCount, long table, long chunkRows,
                           PointerByReference out);

    int hspice_stream_next(Pointer stream, IntByReference hasChunk);

    int hspice_chunk_info_get(Pointer stream, ChunkInfo info);

    int hspice_chunk_values(Pointer stream, long id, PointerByReference values, LongByReference rows);

    void hspice_stream_close(Pointer stream);

    int hspice_convert(String input, String output, int postVersion);

    /** {@code hspice_chunk_info}. */
    @Structure.FieldOrder({"rows", "table", "firstRow", "sweepValue"})
    class ChunkInfo extends Structure {
        public long rows;
        public long table;
        public long firstRow;
        public double sweepValue;
    }
}
