CREATE TABLE inputs(id int, cutoff int, doc jsonb);

CREATE VIEW json_fields AS
SELECT i.id, v.one, v.two, v.ordinal
FROM inputs i, JSON_TABLE(i.doc, '$'
  PASSING i.id AS unused, i.cutoff AS cutoff COLUMNS (
    one int PATH '$.one',
    two int PATH '$.two ? (@ > $cutoff)',
    NESTED PATH '$.items[*]' COLUMNS (ordinal FOR ORDINALITY)
  )) v;

CREATE VIEW json_rows AS
SELECT EXISTS(SELECT 1 FROM JSON_TABLE(i.doc, '$.items[*] ? (@ > $min)'
  PASSING i.cutoff AS min COLUMNS (n int PATH '$'))) AS present
FROM inputs i;
