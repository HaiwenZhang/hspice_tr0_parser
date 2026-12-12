package com.hspice;

import com.sun.jna.Pointer;
import com.sun.jna.ptr.DoubleByReference;
import com.sun.jna.ptr.IntByReference;
import com.sun.jna.ptr.LongByReference;
import com.sun.jna.ptr.PointerByReference;

import java.util.ArrayList;
import java.util.List;
import java.util.OptionalDouble;
import java.util.function.Consumer;

/**
 * An open waveform file (HSPICE binary/ASCII or SPICE3 raw).
 *
 * <pre>{@code
 * try (HspiceFile file = HspiceFile.open("sim.tr0")) {
 *     long id = file.resolve("v(out)");
 *     double[] time = file.readDoubles(0, 0);
 *     double[] vout = file.readDoubles(0, id);
 * }
 * }</pre>
 *
 * Column 0 is the scale. Instances are not thread-safe.
 */
public final class HspiceFile implements AutoCloseable {
    private static final HspiceLibrary LIB = HspiceLibrary.INSTANCE;
    private static final long ALL = -1L; // UINT64_MAX / SIZE_MAX

    private Pointer handle;

    private HspiceFile(Pointer handle) {
        this.handle = handle;
    }

    /** Opens a file, reading only its header. */
    public static HspiceFile open(String path) {
        PointerByReference out = new PointerByReference();
        HspiceException.check(LIB.hspice_open(path, out));
        return new HspiceFile(out.getValue());
    }

    /** Parses waveform data held in memory. */
    public static HspiceFile fromBytes(byte[] data) {
        PointerByReference out = new PointerByReference();
        HspiceException.check(LIB.hspice_open_bytes(data, data.length, out));
        return new HspiceFile(out.getValue());
    }

    /** Converts between formats; the output extension selects the format. */
    public static void convert(String input, String output, int postVersion) {
        HspiceException.check(LIB.hspice_convert(input, output, postVersion));
    }

    /** Library version. */
    public static String version() {
        return LIB.hspice_version();
    }

    private Pointer handle() {
        if (handle == null) {
            throw new IllegalStateException("file is closed");
        }
        return handle;
    }

    public String title() {
        return LIB.hspice_title(handle());
    }

    public String date() {
        return LIB.hspice_date(handle());
    }

    /** "transient", "ac", "dc", "op", "noise", or "unknown". */
    public String analysis() {
        return LIB.hspice_analysis(handle());
    }

    /** For example "hspice-9601-binary". */
    public String format() {
        return LIB.hspice_format(handle());
    }

    /** Sweep parameter name, or null. */
    public String sweepName() {
        return LIB.hspice_sweep_name(handle());
    }

    /** Columns, scale included. */
    public int columnCount() {
        return (int) LIB.hspice_column_count(handle());
    }

    public int tableCount() {
        return (int) LIB.hspice_table_count(handle());
    }

    public String columnName(long id) {
        PointerByReference name = new PointerByReference();
        HspiceException.check(LIB.hspice_column(handle(), id, name, null, null));
        return name.getValue().getString(0, "UTF-8");
    }

    public boolean isComplex(long id) {
        IntByReference complex = new IntByReference();
        HspiceException.check(LIB.hspice_column(handle(), id, null, null, complex));
        return complex.getValue() != 0;
    }

    /** All column names, scale first. */
    public List<String> columnNames() {
        List<String> names = new ArrayList<>();
        for (int id = 0; id < columnCount(); id++) {
            names.add(columnName(id));
        }
        return names;
    }

    /** Column id of a name (exact, then ignoring case and a trailing ')'). */
    public long resolve(String name) {
        LongByReference id = new LongByReference();
        HspiceException.check(LIB.hspice_resolve(handle(), name, id));
        return id.getValue();
    }

    public long rowCount(long table) {
        LongByReference rows = new LongByReference();
        HspiceException.check(LIB.hspice_row_count(handle(), table, rows));
        return rows.getValue();
    }

    public OptionalDouble sweepValue(long table) {
        DoubleByReference value = new DoubleByReference();
        IntByReference has = new IntByReference();
        HspiceException.check(LIB.hspice_sweep_value(handle(), table, value, has));
        return has.getValue() != 0 ? OptionalDouble.of(value.getValue()) : OptionalDouble.empty();
    }

    /** {start, count} of the rows of {@code table} whose scale lies in [t0, t1]. */
    public long[] findRows(long table, double t0, double t1) {
        LongByReference start = new LongByReference();
        LongByReference count = new LongByReference();
        HspiceException.check(LIB.hspice_find_rows(handle(), table, t0, t1, start, count));
        return new long[] {start.getValue(), count.getValue()};
    }

    /** Every row of a real column. */
    public double[] readDoubles(long table, long id) {
        return readDoubles(table, id, 0, rowCount(table));
    }

    /** Rows {@code start .. start+count} of a real column. */
    public double[] readDoubles(long table, long id, long start, long count) {
        double[] out = new double[(int) count];
        LongByReference written = new LongByReference();
        HspiceException.check(LIB.hspice_read_f64(handle(), table, id, start, count, out, count, written));
        return written.getValue() == count ? out : java.util.Arrays.copyOf(out, (int) written.getValue());
    }

    /** Every row of a real column as floats. */
    public float[] readFloats(long table, long id) {
        long count = rowCount(table);
        float[] out = new float[(int) count];
        LongByReference written = new LongByReference();
        HspiceException.check(LIB.hspice_read_f32(handle(), table, id, 0, count, out, count, written));
        return out;
    }

    /** Every row of a complex column, interleaved (re, im). */
    public double[] readComplex(long table, long id) {
        long count = rowCount(table);
        double[] out = new double[(int) (2 * count)];
        LongByReference written = new LongByReference();
        HspiceException.check(LIB.hspice_read_c64(handle(), table, id, 0, count, out, count, written));
        return out;
    }

    /** One chunk passed to {@link #stream}. Valid only during the callback. */
    public static final class Chunk {
        private final Pointer stream;
        private final boolean[] complex;
        public final long rows;
        public final long table;
        public final long firstRow;
        public final double sweepValue;

        private Chunk(Pointer stream, boolean[] complex, HspiceLibrary.ChunkInfo info) {
            this.stream = stream;
            this.complex = complex;
            this.rows = info.rows;
            this.table = info.table;
            this.firstRow = info.firstRow;
            this.sweepValue = info.sweepValue;
        }

        /** Values of a column: rows doubles, or 2*rows interleaved for complex. */
        public double[] values(long id) {
            PointerByReference values = new PointerByReference();
            LongByReference rows = new LongByReference();
            HspiceException.check(LIB.hspice_chunk_values(stream, id, values, rows));
            int length = (int) rows.getValue();
            return values.getValue().getDoubleArray(0, complex[(int) id] ? 2 * length : length);
        }
    }

    /**
     * Streams the given columns (all when {@code ids} is empty) of every
     * table, {@code chunkRows} rows at a time.
     */
    public void stream(long[] ids, long chunkRows, Consumer<Chunk> consumer) {
        PointerByReference out = new PointerByReference();
        HspiceException.check(LIB.hspice_stream_open(handle(), ids, ids.length, ALL, chunkRows, out));
        Pointer stream = out.getValue();
        boolean[] complex = new boolean[columnCount()];
        for (int id = 0; id < complex.length; id++) {
            complex[id] = isComplex(id);
        }
        try {
            IntByReference has = new IntByReference();
            HspiceLibrary.ChunkInfo info = new HspiceLibrary.ChunkInfo();
            while (true) {
                HspiceException.check(LIB.hspice_stream_next(stream, has));
                if (has.getValue() == 0) {
                    break;
                }
                HspiceException.check(LIB.hspice_chunk_info_get(stream, info));
                consumer.accept(new Chunk(stream, complex, info));
            }
        } finally {
            LIB.hspice_stream_close(stream);
        }
    }

    @Override
    public void close() {
        if (handle != null) {
            LIB.hspice_close(handle);
            handle = null;
        }
    }
}
