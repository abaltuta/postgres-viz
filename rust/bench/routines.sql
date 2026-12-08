CREATE SCHEMA track;
CREATE TABLE track.events("when" timestamptz, actor bigint, "Actor 🗺" text);
CREATE PROCEDURE track.log_event(bigint) LANGUAGE plpgsql AS $$
BEGIN
   INSERT INTO track.events("when", actor)
       VALUES (CURRENT_TIMESTAMP, $1);
END;
$$;
CREATE PROCEDURE track.sql_log(text) LANGUAGE sql AS $$
 INSERT INTO track.events("Actor 🗺") VALUES ($1);
$$;
CREATE FUNCTION track.echo(integer) RETURNS int LANGUAGE plpgsql AS $$
BEGIN RETURN $1; END
$$;
CREATE FUNCTION track.zero() RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN 0; END;$$;
CREATE FUNCTION track.yes() RETURNS boolean LANGUAGE sql AS $$ SELECT true; $$;
CREATE FUNCTION track.standard(bigint) RETURNS bigint LANGUAGE sql RETURN $1;

CREATE SCHEMA reports;
CREATE TABLE reports.people(id bigint, active boolean);
CREATE VIEW reports.recent AS
SELECT p.id AS person, e."when" AS happened
FROM track.events AS e JOIN reports.people AS p ON e.actor = p.id
WHERE p.active;
