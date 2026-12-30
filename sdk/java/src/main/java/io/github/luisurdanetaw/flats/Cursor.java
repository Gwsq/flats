package io.github.luisurdanetaw.flats;

import java.lang.foreign.MemorySegment;
import java.lang.ref.Cleaner;
import java.lang.ref.Reference;
import java.util.Iterator;
import java.util.List;
import java.util.NoSuchElementException;
import java.util.Spliterator;
import java.util.Spliterators;
import java.util.stream.Stream;
import java.util.stream.StreamSupport;

/**
 * The rows of one statement, read lazily in chunks; see {@link Database#query}.
 * It sees one snapshot: rows written after it was opened are not in it.
 *
 * <p>Close it, ideally with try-with-resources. Until then it keeps its
 * snapshot alive. Use it from one thread at a time.
 */
public final class Cursor implements Iterator<Row>, AutoCloseable {
    /** The native cursor. Separate from the Cursor so a Cleaner can own it. */
    private static final class Handle implements Runnable {
        private MemorySegment cursor;

        Handle(MemorySegment cursor) {
            this.cursor = cursor;
        }

        synchronized Result next(int maxRows) {
            if (cursor == null) {
                return null;
            }
            return Result.read(out -> Native.check(Native.cursorNext(cursor, maxRows, out)));
        }

        @Override
        public synchronized void run() {
            if (cursor != null) {
                Native.cursorFree(cursor);
                cursor = null;
            }
        }
    }

    private final Handle handle;
    private final Cleaner.Cleanable cleanable;
    private final int chunkRows;
    private final List<String> columns;
    private Iterator<Row> chunk;
    private boolean done;

    Cursor(MemorySegment cursor, int chunkRows) {
        this.handle = new Handle(cursor);
        this.cleanable = Database.CLEANER.register(this, handle);
        this.chunkRows = chunkRows;
        // The column names come with the first chunk.
        this.columns = fill();
    }

    private List<String> fill() {
        Result result;
        try {
            result = handle.next(chunkRows);
        } catch (Throwable t) {
            close();
            throw t;
        } finally {
            // Cleaned up mid-read, a cursor would look exhausted.
            Reference.reachabilityFence(this);
        }
        if (result == null || result.isEmpty()) {
            close();
        } else {
            chunk = result.iterator();
        }
        return result == null ? List.of() : result.columns();
    }

    /**
     * The column names, known before the first row is read.
     *
     * @return an unmodifiable list
     */
    public List<String> columns() {
        return columns;
    }

    /**
     * Whether another row is left. May read the next chunk.
     *
     * @throws FlatsException if reading fails; the cursor is then closed
     */
    @Override
    public boolean hasNext() {
        while (!done && !chunk.hasNext()) {
            fill();
        }
        return !done;
    }

    @Override
    public Row next() {
        if (!hasNext()) {
            throw new NoSuchElementException();
        }
        return chunk.next();
    }

    /**
     * The remaining rows as a stream. Closing the stream closes the cursor.
     *
     * @return a sequential stream
     */
    public Stream<Row> stream() {
        int traits = Spliterator.ORDERED | Spliterator.NONNULL;
        return StreamSupport.stream(Spliterators.spliteratorUnknownSize(this, traits), false).onClose(this::close);
    }

    /** Releases the cursor; iteration then simply ends. Idempotent. */
    @Override
    public void close() {
        done = true;
        chunk = null;
        cleanable.clean();
    }
}
