package io.github.luisurdanetaw.flats;

/**
 * Every error Flats reports. Catch the nested subclass you care about; each
 * matches one status code of the C library.
 */
public class FlatsException extends RuntimeException {
    private static final long serialVersionUID = 1L;

    /** The status code of the C library. */
    private final int code;

    FlatsException(int code, String message) {
        super(message);
        this.code = code;
    }

    /**
     * The numeric status from the C library ({@code FLATS_ERR_*}).
     *
     * @return the status code
     */
    public int code() {
        return code;
    }

    static FlatsException of(int code, String message) {
        return switch (code) {
            case 1 -> new InvalidArgument(message);
            case 2 -> new Query(message);
            case 3 -> new Engine(message);
            case 4 -> new Internal(message);
            case 5 -> new Interrupted(message);
            default -> new FlatsException(code, message);
        };
    }

    /**
     * A value the schema refuses or a malformed argument: a wrong vector
     * length, NaN, a {@code null}, a name that is not a plain identifier.
     */
    public static final class InvalidArgument extends FlatsException {
        private static final long serialVersionUID = 1L;

        InvalidArgument(String message) {
            super(1, message);
        }
    }

    /** The statement did not parse or bind, or named something missing. */
    public static final class Query extends FlatsException {
        private static final long serialVersionUID = 1L;

        Query(String message) {
            super(2, message);
        }
    }

    /** The engine refused or failed: a duplicate key, a full collection, I/O. */
    public static final class Engine extends FlatsException {
        private static final long serialVersionUID = 1L;

        Engine(String message) {
            super(3, message);
        }
    }

    /** A bug in Flats. */
    public static final class Internal extends FlatsException {
        private static final long serialVersionUID = 1L;

        Internal(String message) {
            super(4, message);
        }
    }

    /**
     * The statement was stopped by {@link Database#interrupt} or by its
     * timeout. Nothing it would have written was written.
     */
    public static final class Interrupted extends FlatsException {
        private static final long serialVersionUID = 1L;

        Interrupted(String message) {
            super(5, message);
        }
    }
}
