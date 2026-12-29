package io.github.luisurdanetaw.flats;

/**
 * One column, as {@link Database#describe} lists it.
 *
 * @param name the column's name
 * @param type {@code "INT"}, {@code "FLOAT"}, {@code "TEXT"} or {@code "VECTOR(n)"}
 * @param primaryKey whether it is the collection's key
 */
public record ColumnInfo(String name, String type, boolean primaryKey) {}
