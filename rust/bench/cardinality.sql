CREATE TABLE inputs(id int, n int, xs int[], doc xml);

CREATE VIEW exists_test AS
SELECT n,
  EXISTS(SELECT 1 FROM generate_series(1, inputs.n)) AS ranged,
  EXISTS(SELECT generate_series(1, inputs.n)) AS target,
  EXISTS(SELECT count(*) FROM generate_series(1, inputs.n)) AS aggregated,
  EXISTS(SELECT 1 FROM (SELECT generate_series(1, inputs.n)) q) AS derived,
  EXISTS(WITH q AS (SELECT generate_series(1, inputs.n)) SELECT 1 FROM q) AS withq,
  EXISTS(SELECT 1 FROM unnest(inputs.xs)) AS arrays,
  EXISTS(SELECT 1 FROM XMLTABLE('/d/a' PASSING inputs.doc
    COLUMNS a int PATH '.' DEFAULT inputs.id)) AS docs,
  ARRAY(SELECT i.id FROM inputs i ORDER BY i.n) AS sorted_array,
  EXISTS(SELECT 1 FROM (SELECT DISTINCT i.n FROM inputs i) q OFFSET 1) AS ranks
FROM inputs;

CREATE VIEW nullable_test AS
SELECT n,
  EXISTS(SELECT 1 FROM (VALUES(1)) q
    LEFT JOIN LATERAL generate_series(1, inputs.n) g ON true) AS preserved,
  EXISTS(SELECT 1 FROM (VALUES(1)) q
    LEFT JOIN LATERAL (SELECT 1 AS val FROM generate_series(1, inputs.n)) g ON true
    WHERE g.val IS NOT NULL) AS filtered,
  EXISTS(SELECT 1 FROM (VALUES(1)) q
    LEFT JOIN LATERAL generate_series(1, inputs.n) g ON true OFFSET 1) AS offset_rows
FROM inputs;

CREATE VIEW ties_test AS
SELECT EXISTS(SELECT 1 FROM (
  SELECT i.n FROM inputs i ORDER BY i.n FETCH FIRST 1 ROW WITH TIES
) q OFFSET 1) AS tied;

CREATE VIEW distinct_on_test AS
SELECT EXISTS(SELECT 1 FROM (
  SELECT DISTINCT ON (i.n) i.id FROM inputs i ORDER BY i.n, i.id
) q OFFSET 1) AS distinct_rank,
EXISTS(SELECT 1 FROM (SELECT DISTINCT i.n FROM inputs i) q OFFSET 0) AS no_offset;

CREATE FUNCTION expand_input(inputs) RETURNS SETOF int LANGUAGE sql
AS $$ SELECT generate_series(1, ($1).n) $$;

CREATE VIEW set_method_test AS
SELECT EXISTS(SELECT i.expand_input FROM inputs i) AS dot_method,
       EXISTS(SELECT (i).expand_input FROM inputs i) AS indirect_method;
