-- Load into an empty database with psql -v parts=20 -v width=300.
\if :{?operation}
\else
\set operation 'UNION ALL'
\endif
SELECT ' ' || op || ' ' AS separator
FROM (VALUES ('UNION ALL'), ('UNION'), ('INTERSECT'), ('EXCEPT ALL')) AS ops(op)
WHERE op = :'operation'
\gset

SELECT format('CREATE TABLE part_%s (%s)', n, cols)
FROM generate_series(1, :parts) n
CROSS JOIN (
  SELECT string_agg(format('metric_%s integer', i), ', ' ORDER BY i) cols
  FROM generate_series(1, :width) i
) columns
\gexec

-- The routine keeps the stars in its source. PostgreSQL expands them in views.
\if :{?routine}
SELECT format('CREATE FUNCTION combined() RETURNS SETOF part_1 LANGUAGE sql AS %L',
              string_agg(format('SELECT * FROM part_%s', n), :'separator' ORDER BY n))
FROM generate_series(1, :parts) n
\gexec
\else
SELECT 'CREATE VIEW combined AS ' ||
       string_agg(format('SELECT * FROM part_%s', n), :'separator' ORDER BY n)
FROM generate_series(1, :parts) n
\gexec
\endif
