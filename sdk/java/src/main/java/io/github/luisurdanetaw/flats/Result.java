package io.github.luisurdanetaw.flats;

import static java.lang.foreign.ValueLayout.ADDRESS;
import static java.lang.foreign.ValueLayout.JAVA_FLOAT;
import static java.lang.foreign.ValueLayout.JAVA_LONG;

import java.lang.foreign.Arena;
import java.lang.foreign.MemorySegment;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Iterator;
import java.util.List;
import java.util.stream.Stream;

/**
 * The rows of one statement, copied into the Java heap: nothing to close, and
 * safe to share. A write statement returns an empty result with no columns.
 */
public final class Result implements Iterable<Row> {
    private final List<String> columns;
    private final List<Row> rows;

    private Result(List<String> columns, List<Row> rows) {
        this.columns = columns;
        this.rows = rows;
    }

    /** A call that fills in a {@code flats_result **}, or throws. */
    interface Producer {
        void call(MemorySegment out);
    }

    /** Runs {@code producer}, copies its result and frees it. */
    static Result read(Producer producer) {
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment out = arena.allocate(ADDRESS);
            producer.call(out);
            MemorySegment res = out.get(ADDRESS, 0);
            try {
                return copy(arena, res);
            } finally {
                Native.resultFree(res);
            }
        }
    }

    private static Result copy(Arena arena, MemorySegment res) {
        int width = Math.toIntExact(Native.resultColumnCount(res));
        int height = Math.toIntExact(Native.resultRowCount(res));
        List<String> names = new ArrayList<>(width);
        for (int c = 0; c < width; c++) {
            names.add(Native.cString(Native.resultColumnName(res, c)));
        }
        List<String> columns = List.copyOf(names);
        MemorySegment length = arena.allocate(JAVA_LONG);
        List<Row> rows = new ArrayList<>(height);
        for (int r = 0; r < height; r++) {
            Object[] cells = new Object[width];
            for (int c = 0; c < width; c++) {
                cells[c] = cell(res, r, c, length);
            }
            rows.add(new Row(columns, cells));
        }
        return new Result(columns, Collections.unmodifiableList(rows));
    }

    private static Object cell(MemorySegment res, long row, long col, MemorySegment length) {
        int type = Native.resultType(res, row, col);
        switch (type) {
            case Native.TYPE_INT:
                return Native.resultInt(res, row, col);
            case Native.TYPE_FLOAT:
                return Native.resultFloat(res, row, col);
            case Native.TYPE_TEXT:
                MemorySegment text = Native.resultText(res, row, col, length);
                return Values.text(text, length.get(JAVA_LONG, 0));
            case Native.TYPE_VECTOR:
                MemorySegment vector = Native.resultVector(res, row, col, length);
                return vector.reinterpret(length.get(JAVA_LONG, 0) * Float.BYTES).toArray(JAVA_FLOAT);
            default:
                throw new FlatsException.Internal("unknown cell type " + type + " at row " + row + ", column " + col);
        }
    }

    /**
     * The column names, in order.
     *
     * @return an unmodifiable list
     */
    public List<String> columns() {
        return columns;
    }

    /**
     * Every row, in order.
     *
     * @return an unmodifiable list
     */
    public List<Row> rows() {
        return rows;
    }

    /**
     * One row.
     *
     * @param index the row's position, from 0
     * @return the row
     */
    public Row get(int index) {
        return rows.get(index);
    }

    /**
     * The number of rows.
     *
     * @return the count
     */
    public int size() {
        return rows.size();
    }

    /**
     * Whether there are no rows.
     *
     * @return true if {@link #size} is 0
     */
    public boolean isEmpty() {
        return rows.isEmpty();
    }

    /**
     * The rows as a stream.
     *
     * @return a sequential stream
     */
    public Stream<Row> stream() {
        return rows.stream();
    }

    @Override
    public Iterator<Row> iterator() {
        return rows.iterator();
    }

    @Override
    public String toString() {
        return "Result" + rows;
    }
}
