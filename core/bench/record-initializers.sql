CREATE SCHEMA bench;
CREATE TABLE bench.events (actor bigint);
SELECT format($ddl$
  CREATE PROCEDURE bench.seed() LANGUAGE plpgsql AS $body$
  DECLARE /* 𐐀 */
    %s
  BEGIN
    NULL;
  END;
  $body$
$ddl$, string_agg(format('v%s record := (SELECT ROW(actor) FROM bench.events LIMIT 1);', i), E'\n' ORDER BY i))
FROM generate_series(1, 512) i
\gexec
