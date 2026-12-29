package io.github.luisurdanetaw.flats;

import java.util.ArrayList;
import java.util.List;

/**
 * A nearest-neighbour search being put together; see {@link Database#search}.
 *
 * <pre>{@code
 * Result hits = db.search("docs", embedding)
 *         .top(5)
 *         .where("lang = ? AND year >= ?", "en", 2020)
 *         .returning("id", "score")
 *         .run();
 * }</pre>
 */
public final class Search {
    private final Database db;
    private final String collection;
    private final float[] vector;
    private int k = 10;
    private String where;
    private Object[] params = {};
    private String[] returning = {};

    Search(Database db, String collection, float[] vector) {
        this.db = db;
        this.collection = Values.identifier(collection, "collection");
        if (vector == null) {
            throw new FlatsException.InvalidArgument("the query vector must not be null");
        }
        this.vector = vector;
    }

    /**
     * How many rows to return. The default is 10.
     *
     * @param k the most rows to return
     * @return this
     */
    public Search top(int k) {
        this.k = k;
        return this;
    }

    /**
     * Keeps only matching rows. The filter applies before ranking, so the search
     * still returns {@link #top} rows whenever that many match.
     *
     * @param predicate a V-SQL predicate with a {@code ?} for each value. It is
     *     statement text: never paste outside input into it
     * @param params the values for the placeholders, in order
     * @return this
     */
    public Search where(String predicate, Object... params) {
        this.where = predicate;
        this.params = params;
        return this;
    }

    /**
     * The columns to return, {@code score} and the vector column included.
     * Without this, a search returns every scalar column and no score.
     *
     * @param columns the column names
     * @return this
     */
    public Search returning(String... columns) {
        this.returning = columns;
        return this;
    }

    /**
     * Runs the search.
     *
     * @return the rows, nearest first
     */
    public Result run() {
        StringBuilder sql = new StringBuilder("SEARCH TOP ").append(k).append(" NEAREST TO ? FROM ").append(collection);
        if (where != null) {
            sql.append(" WHERE ").append(where);
        }
        for (int i = 0; i < returning.length; i++) {
            sql.append(i == 0 ? " RETURNING " : ", ").append(Values.identifier(returning[i], "column"));
        }
        List<Object> all = new ArrayList<>(params.length + 1);
        all.add(vector);
        all.addAll(java.util.Arrays.asList(params));
        return db.execute(sql.append(';').toString(), all.toArray());
    }
}
