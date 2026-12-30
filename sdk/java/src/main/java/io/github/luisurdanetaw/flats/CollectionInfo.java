package io.github.luisurdanetaw.flats;

/**
 * One collection, as {@link Database#collections} lists it.
 *
 * @param name the collection's name
 * @param dimension the length of its vectors
 * @param capacity the most rows it can hold
 * @param rows the live rows it holds now
 * @param primaryKey the name of its key column
 */
public record CollectionInfo(String name, long dimension, long capacity, long rows, String primaryKey) {}
