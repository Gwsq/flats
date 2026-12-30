package io.github.luisurdanetaw.flats;

import java.util.Arrays;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * One row. Cells are {@link Long} (INT), {@link Double} (FLOAT and
 * {@code score}), {@link String} (TEXT) or {@code float[]} (VECTOR), and never
 * {@code null}: V-SQL has no NULLs.
 */
public final class Row {
    private final List<String> columns;
    private final Object[] cells;

    Row(List<String> columns, Object[] cells) {
        this.columns = columns;
        this.cells = cells;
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
     * A cell by position.
     *
     * @param index the column's position, from 0
     * @return the value
     */
    public Object get(int index) {
        return cells[index];
    }

    /**
     * A cell by column name.
     *
     * @param column the column's name
     * @return the value
     * @throws IllegalArgumentException if the row has no such column
     */
    public Object get(String column) {
        int index = columns.indexOf(column);
        if (index < 0) {
            throw new IllegalArgumentException("no column " + column + " in " + columns);
        }
        return cells[index];
    }

    /**
     * An INT cell.
     *
     * @param column the column's name
     * @return the value
     */
    public long getLong(String column) {
        return cell(column, Long.class);
    }

    /**
     * A FLOAT cell, {@code score} included, or an INT cell widened.
     *
     * @param column the column's name
     * @return the value
     */
    public double getDouble(String column) {
        return cell(column, Number.class).doubleValue();
    }

    /**
     * A TEXT cell.
     *
     * @param column the column's name
     * @return the value
     */
    public String getString(String column) {
        return cell(column, String.class);
    }

    /**
     * A VECTOR cell.
     *
     * @param column the column's name
     * @return the components; this array is the row's own, not a copy
     */
    public float[] getVector(String column) {
        return cell(column, float[].class);
    }

    private <T> T cell(String column, Class<T> type) {
        Object value = get(column);
        if (!type.isInstance(value)) {
            throw new IllegalArgumentException("column " + column + " holds a " + value.getClass().getSimpleName()
                    + ", not a " + type.getSimpleName());
        }
        return type.cast(value);
    }

    /**
     * The row as a map, in column order. It can be passed back to
     * {@link Database#upsert} if it has every column.
     *
     * @return an unmodifiable map from column name to value
     */
    public Map<String, Object> toMap() {
        Map<String, Object> map = new LinkedHashMap<>();
        for (int i = 0; i < cells.length; i++) {
            map.put(columns.get(i), cells[i]);
        }
        return Collections.unmodifiableMap(map);
    }

    /** Compares columns and values; vectors compare by their components. */
    @Override
    public boolean equals(Object other) {
        return other instanceof Row row && columns.equals(row.columns) && Arrays.deepEquals(cells, row.cells);
    }

    @Override
    public int hashCode() {
        return 31 * columns.hashCode() + Arrays.deepHashCode(cells);
    }

    @Override
    public String toString() {
        StringBuilder out = new StringBuilder("{");
        for (int i = 0; i < cells.length; i++) {
            out.append(i == 0 ? "" : ", ").append(columns.get(i)).append('=');
            out.append(cells[i] instanceof float[] vector ? Arrays.toString(vector) : cells[i]);
        }
        return out.append('}').toString();
    }
}
