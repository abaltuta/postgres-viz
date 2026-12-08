CREATE SCHEMA bench;

SELECT format('CREATE TABLE bench.feed_%s (id bigint PRIMARY KEY, metric numeric, note text)', n)
FROM generate_series(1,256) n
\gexec
