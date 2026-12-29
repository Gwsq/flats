package io.github.luisurdanetaw.flats;

import static java.lang.foreign.ValueLayout.ADDRESS;
import static java.lang.foreign.ValueLayout.JAVA_BYTE;
import static java.lang.foreign.ValueLayout.JAVA_DOUBLE;
import static java.lang.foreign.ValueLayout.JAVA_FLOAT;
import static java.lang.foreign.ValueLayout.JAVA_INT;
import static java.lang.foreign.ValueLayout.JAVA_LONG;

import java.lang.foreign.Arena;
import java.lang.foreign.MemorySegment;
import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.StandardCharsets;
import java.util.Collection;
import java.util.regex.Pattern;

/** Java values on their way into the library. */
final class Values {
    private static final Pattern IDENTIFIER = Pattern.compile("[A-Za-z_][A-Za-z0-9_]*");

    private Values() {}

    /**
     * A collection or column name, checked: names are statement text, so they
     * must be plain identifiers. Values go in parameters.
     */
    static String identifier(String name, String what) {
        if (name == null || !IDENTIFIER.matcher(name).matches()) {
            throw new FlatsException.InvalidArgument(what + " must be a plain identifier, got: " + name);
        }
        return name;
    }

    /**
     * UTF-8 bytes. An unpaired surrogate is refused: the usual conversion would
     * quietly store {@code ?} in its place.
     */
    static MemorySegment utf8(Arena arena, String text, String what) {
        ByteBuffer bytes;
        try {
            bytes = StandardCharsets.UTF_8.newEncoder().encode(CharBuffer.wrap(text));
        } catch (CharacterCodingException e) {
            throw new FlatsException.InvalidArgument(what + " is not valid Unicode (an unpaired surrogate)");
        }
        MemorySegment source = MemorySegment.ofBuffer(bytes);
        MemorySegment copy = arena.allocate(Math.max(1, source.byteSize()));
        copy.copyFrom(source);
        return copy.asSlice(0, source.byteSize());
    }

    /** A NUL-terminated string. A NUL inside would silently cut it short. */
    static MemorySegment cString(Arena arena, String text, String what) {
        if (text == null) {
            throw new FlatsException.InvalidArgument(what + " must not be null");
        }
        if (text.indexOf('\0') >= 0) {
            throw new FlatsException.InvalidArgument(what + " must not contain a NUL character");
        }
        MemorySegment bytes = utf8(arena, text, what);
        MemorySegment copy = arena.allocate(bytes.byteSize() + 1); // zeroed
        copy.copyFrom(bytes);
        return copy;
    }

    static boolean isInteger(Object value) {
        return value instanceof Integer || value instanceof Long || value instanceof Short || value instanceof Byte;
    }

    static boolean isFloat(Object value) {
        return value instanceof Double || value instanceof Float;
    }

    /** {@code value} as vector components, or {@code null} if it is not a vector. */
    static float[] vector(Object value, String what) {
        if (value instanceof float[] floats) {
            return floats;
        }
        if (value instanceof double[] doubles) {
            float[] floats = new float[doubles.length];
            for (int i = 0; i < floats.length; i++) {
                floats[i] = (float) doubles[i];
            }
            return floats;
        }
        if (value instanceof Collection<?> items) {
            float[] floats = new float[items.size()];
            int i = 0;
            for (Object item : items) {
                if (!isInteger(item) && !isFloat(item)) {
                    throw new FlatsException.InvalidArgument(what + ": a vector holds numbers, got " + typeOf(item));
                }
                floats[i++] = ((Number) item).floatValue();
            }
            return floats;
        }
        return null;
    }

    static MemorySegment floats(Arena arena, float[] vector) {
        return vector.length == 0 ? arena.allocate(JAVA_FLOAT) : arena.allocateFrom(JAVA_FLOAT, vector);
    }

    static FlatsException unsupported(Object value, String what) {
        return new FlatsException.InvalidArgument(what + ": " + typeOf(value) + " is not a V-SQL value");
    }

    private static String typeOf(Object value) {
        return value == null ? "null" : value.getClass().getName();
    }

    /** {@code values} as a {@code flats_param} array living in {@code arena}. */
    static MemorySegment params(Arena arena, Object[] values) {
        long size = Native.PARAM.byteSize();
        MemorySegment array = arena.allocate(size * Math.max(1, values.length), Native.PARAM.byteAlignment());
        for (int i = 0; i < values.length; i++) {
            String what = "parameter " + (i + 1);
            MemorySegment param = array.asSlice(i * size, size);
            Object value = values[i];
            if (isInteger(value)) {
                param.set(JAVA_INT, 0, Native.TYPE_INT);
                param.set(JAVA_LONG, 8, ((Number) value).longValue());
            } else if (isFloat(value)) {
                param.set(JAVA_INT, 0, Native.TYPE_FLOAT);
                param.set(JAVA_DOUBLE, 16, ((Number) value).doubleValue());
            } else if (value instanceof String text) {
                MemorySegment bytes = utf8(arena, text, what);
                param.set(JAVA_INT, 0, Native.TYPE_TEXT);
                param.set(ADDRESS, 24, bytes);
                param.set(JAVA_LONG, 32, bytes.byteSize());
            } else {
                float[] vector = vector(value, what);
                if (vector == null) {
                    throw unsupported(value, what);
                }
                param.set(JAVA_INT, 0, Native.TYPE_VECTOR);
                param.set(ADDRESS, 40, floats(arena, vector));
                param.set(JAVA_LONG, 48, vector.length);
            }
        }
        return array;
    }

    /** Copies {@code length} bytes of UTF-8 out of the library. */
    static String text(MemorySegment pointer, long length) {
        return new String(pointer.reinterpret(length).toArray(JAVA_BYTE), StandardCharsets.UTF_8);
    }
}
