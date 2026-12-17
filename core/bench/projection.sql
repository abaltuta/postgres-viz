\ir plain.sql

SELECT format('CREATE VIEW bench.report_%s AS SELECT id, metric, note FROM bench.feed_%s', n, n)
FROM generate_series(1,256) n
\gexec
