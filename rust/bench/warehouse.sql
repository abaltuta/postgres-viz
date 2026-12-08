CREATE SCHEMA warehouse;
CREATE SCHEMA published;

SELECT format('CREATE TABLE warehouse.feed_%s (%s)', n, cols)
FROM generate_series(1,96) n
CROSS JOIN (
  SELECT string_agg(format('metric_%s numeric', i), ', ' ORDER BY i) cols
  FROM generate_series(1,96) i
) collist
\gexec

SELECT format('CREATE VIEW published.report_%s AS SELECT %s FROM warehouse.feed_%s', n, cols, n)
FROM generate_series(1,96) n
CROSS JOIN (
  SELECT string_agg(format('metric_%s + %s AS result_%s', i, i, i), ', ' ORDER BY i) cols
  FROM generate_series(1,48) i
) collist
\gexec

ANALYZE;
