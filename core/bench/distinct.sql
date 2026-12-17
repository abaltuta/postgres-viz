-- Use -v parts=20 -v width=300. Set -v page=1 for a paginated outer query.
\set routine 1
\ir union-all.sql

\if :{?page}
\set prefix 'SELECT * FROM ('
\set suffix ') deduplicated LIMIT 100 OFFSET 10'
\else
\set prefix ''
\set suffix ''
\endif

SELECT format('CREATE OR REPLACE FUNCTION combined() RETURNS SETOF part_1 LANGUAGE sql AS %L',
              :'prefix' || 'SELECT DISTINCT * FROM (' ||
              string_agg(format('SELECT * FROM part_%s', n), ' UNION ALL ' ORDER BY n) ||
              ') feed' || :'suffix')
FROM generate_series(1, :parts) n
\gexec
