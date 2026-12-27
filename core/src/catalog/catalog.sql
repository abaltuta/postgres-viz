-- $1 selects starting schemas (NULL uses the defaults), $2 excludes schemas
-- even when following routine dependencies, and $3 enables foreign keys.
WITH RECURSIVE
rels AS (
  SELECT c.oid,c.relname,n.nspname,c.relkind FROM pg_class c
  JOIN pg_namespace n ON n.oid=c.relnamespace
  WHERE c.relkind IN ('r','p','v','m','f')
    AND CASE WHEN $1::text[] IS NULL THEN n.nspname !~ '^pg_' AND n.nspname<>'information_schema'
          AND NOT(n.nspname=ANY($2::text[])) ELSE n.nspname=ANY($1) END
    AND NOT EXISTS(SELECT FROM pg_depend x WHERE x.classid='pg_class'::regclass AND x.objid=c.oid AND x.deptype='e')
),
cols AS (
  SELECT a.attrelid,a.attnum,a.attname,a.atttypid,format_type(a.atttypid,a.atttypmod) AS typename
  FROM pg_attribute a JOIN rels r ON r.oid=a.attrelid WHERE a.attnum>0 AND NOT a.attisdropped
),
cons AS (
  SELECT c.*,r.nspname FROM pg_constraint c JOIN rels r ON r.oid=c.conrelid
  WHERE (c.contype IN ('p','u','c','x','n') OR (c.contype='f' AND $3 AND c.confrelid IN (SELECT oid FROM rels)))
    AND NOT EXISTS(SELECT FROM pg_depend x WHERE x.classid='pg_constraint'::regclass AND x.objid=c.oid AND x.deptype='e')
),
fk AS (
  SELECT c.*,'fk:['||conrelid::text||','||to_json(conname)::text||']' AS id FROM cons c WHERE contype='f'
),
idx AS (
  SELECT i.indexrelid AS oid,i.indrelid,i.indkey,i.indnkeyatts,c.relname,r.nspname,pg_get_indexdef(i.indexrelid,0,true) AS sql
  FROM pg_index i JOIN rels r ON r.oid=i.indrelid JOIN pg_class c ON c.oid=i.indexrelid
  WHERE NOT EXISTS(SELECT FROM pg_constraint k WHERE k.conindid=i.indexrelid AND k.contype IN ('p','u','x'))
    AND NOT EXISTS(SELECT FROM pg_depend x WHERE x.classid='pg_class'::regclass AND x.objid=c.oid AND x.deptype='e')
),
expression_indexes(source,oid,indrelid,indkey,indnkeyatts) AS (
  SELECT 'i'||oid,oid,indrelid,indkey,indnkeyatts FROM idx
  UNION ALL SELECT 'k'||k.oid,i.indexrelid,i.indrelid,i.indkey,i.indnkeyatts FROM cons k
    JOIN pg_index i ON i.indexrelid=k.conindid WHERE k.contype='x'
),
trg AS (
  SELECT t.*,r.nspname FROM pg_trigger t JOIN rels r ON r.oid=t.tgrelid
  WHERE NOT t.tgisinternal AND NOT EXISTS(SELECT FROM pg_depend x WHERE x.classid='pg_trigger'::regclass AND x.objid=t.oid AND x.deptype='e')
),
trigger_ancestors(trigger_oid,ancestor_oid,parent_oid) AS (
  SELECT oid,oid,tgparentid FROM trg WHERE tgqual IS NOT NULL
  UNION ALL
  SELECT a.trigger_oid,t.oid,t.tgparentid FROM trigger_ancestors a JOIN pg_trigger t ON t.oid=a.parent_oid
),
trigger_reads AS (
  SELECT t.oid,c.attrelid,c.attnum FROM trigger_ancestors a JOIN trg t ON t.oid=a.trigger_oid
  JOIN pg_trigger original ON original.oid=a.ancestor_oid
  CROSS JOIN LATERAL (
    -- Predicate dependencies are recorded on the original trigger. A watched
    -- column already contributes one normal dependency before WHEN is counted.
    SELECT d.refobjsubid FROM pg_depend d WHERE d.classid='pg_trigger'::regclass AND d.objid=original.oid
      AND d.refclassid='pg_class'::regclass AND d.refobjid=original.tgrelid AND d.refobjsubid>0 AND d.deptype='n'
    GROUP BY d.refobjsubid HAVING count(*)>CASE WHEN d.refobjsubid=ANY(original.tgattr) THEN 1 ELSE 0 END
  ) dep
  JOIN pg_attribute source ON source.attrelid=original.tgrelid AND source.attnum=dep.refobjsubid
  JOIN cols c ON c.attrelid=t.tgrelid AND c.attname=source.attname
  WHERE a.parent_oid=0
),
policies AS (
  SELECT p.*,r.nspname,r.relname FROM pg_policy p JOIN rels r ON r.oid=p.polrelid
  WHERE NOT EXISTS(SELECT FROM pg_depend x WHERE x.classid='pg_policy'::regclass AND x.objid=p.oid AND x.deptype='e')
),
policy_deps AS (
  SELECT p.oid,d.refclassid,d.refobjid,d.refobjsubid FROM policies p
  JOIN pg_depend d ON d.classid='pg_policy'::regclass AND d.objid=p.oid AND d.deptype IN ('a','n')
  WHERE NOT(d.refclassid='pg_class'::regclass AND d.refobjid=p.polrelid AND d.refobjsubid=0)
),
vdeps AS (
  SELECT w.ev_class,d.refclassid,d.refobjid,d.refobjsubid FROM pg_rewrite w JOIN rels v ON v.oid=w.ev_class
  JOIN pg_depend d ON d.classid='pg_rewrite'::regclass AND d.objid=w.oid
  WHERE w.rulename='_RETURN' AND v.relkind IN ('v','m') AND d.deptype='n'
    AND NOT(d.refclassid='pg_class'::regclass AND w.ev_class=d.refobjid)
),
defaults AS (
  SELECT a.adrelid,a.adnum,d.refclassid,d.refobjid,d.refobjsubid FROM pg_attrdef a JOIN rels r ON r.oid=a.adrelid
  JOIN pg_depend d ON d.classid='pg_attrdef'::regclass AND d.objid=a.oid AND d.deptype IN ('n','a')
  WHERE NOT(d.refclassid='pg_class'::regclass AND d.refobjid=a.adrelid AND d.refobjsubid=a.adnum)
    AND NOT EXISTS(SELECT FROM pg_depend x WHERE x.classid='pg_attrdef'::regclass AND x.objid=a.oid AND x.deptype='e')
),
raw_expression_sources(source,kind,classid,oid,tree,attached_proc) AS NOT MATERIALIZED (
  SELECT 'r'||w.ev_class,'calls','pg_rewrite'::regclass,w.oid,w.ev_action::text,0::oid
    FROM pg_rewrite w JOIN rels v ON v.oid=w.ev_class WHERE w.rulename='_RETURN' AND v.relkind IN ('v','m')
  UNION ALL SELECT 'p'||p.oid,'calls','pg_policy'::regclass,p.oid,pg_catalog.concat_ws(' ',p.polqual,p.polwithcheck),0
    FROM policies p
  UNION ALL SELECT 'g'||a.trigger_oid,'calls','pg_trigger'::regclass,t.oid,t.tgqual::text,t.tgfoid
    FROM trigger_ancestors a JOIN pg_trigger t ON t.oid=a.ancestor_oid WHERE a.parent_oid=0
  UNION ALL SELECT 'c'||a.adrelid||'_'||a.adnum,'default','pg_attrdef'::regclass,a.oid,a.adbin::text,0
    FROM pg_attrdef a JOIN rels r ON r.oid=a.adrelid
    WHERE NOT EXISTS(SELECT FROM pg_depend x WHERE x.classid='pg_attrdef'::regclass AND x.objid=a.oid AND x.deptype='e')
  UNION ALL SELECT 'k'||k.oid,'calls','pg_constraint'::regclass,k.oid,k.conbin::text,0
    FROM cons k WHERE k.contype<>'f'
  UNION ALL SELECT e.source,'calls','pg_class'::regclass,i.indexrelid,pg_catalog.concat_ws(' ',i.indexprs,i.indpred),0
    FROM expression_indexes e JOIN pg_index i ON i.indexrelid=e.oid
  UNION ALL SELECT 'f'||p.oid,'calls','pg_proc'::regclass,p.oid,pg_catalog.concat_ws(' ',p.proargdefaults,/*SQL_BODY*/),p.prosupport::oid
    FROM pg_proc p WHERE (/*SQL_BODY*/ IS NOT NULL OR p.pronargdefaults>0)
),
-- Only trees with a possible call dependency can affect expression links.
expression_sources AS MATERIALIZED (
  SELECT s.* FROM raw_expression_sources s
  WHERE EXISTS (SELECT FROM pg_depend d WHERE d.classid=s.classid AND d.objid=s.oid
    AND d.refclassid IN ('pg_proc'::regclass,'pg_operator'::regclass)
    AND (d.deptype='n' OR (d.deptype='a' AND s.classid IN ('pg_attrdef'::regclass,'pg_policy'::regclass))))
),
-- pg_depend records the same object dependency for an invocation and a
-- regproc, regprocedure, regoper or regoperator Const. Inspect only trees
-- containing those bootstrap type OIDs.
-- Remove escaped token characters before matching node delimiters.
handle_trees AS MATERIALIZED (
  SELECT source,pg_catalog.regexp_replace(tree,$re$\\.$re$,'','g') AS tree FROM expression_sources
  WHERE tree ~ $re$\{CONST :consttype (24|2202|2203|2204) $re$
),
-- Const values use native Datum byte order. The pinned jsonb_set default true
-- supplies a known value independently of the client's architecture.
datum_layout AS (
  SELECT proargdefaults::text ~ $re$:constvalue 1 \[ 1 $re$ AS little_endian
    FROM pg_proc WHERE oid='pg_catalog.jsonb_set(pg_catalog.jsonb,pg_catalog.text[],pg_catalog.jsonb,pg_catalog.bool)'::pg_catalog.regprocedure
),
-- The four OID bytes occupy the low bits of Datum. The catalog prints char
-- values, so mask each byte before assembling the unsigned OID.
object_handles(source,classid,objid) AS (
  SELECT h.source,CASE WHEN m[1] IN ('24','2202') THEN 'pg_proc'::regclass ELSE 'pg_operator'::regclass END,(
    SELECT pg_catalog.sum((b.bytes[CASE WHEN l.little_endian THEN n+1 ELSE pg_catalog.cardinality(b.bytes)-n END]::bigint & 255) << (8*n))::bigint::oid
    FROM (VALUES(0),(1),(2),(3)) AS octet(n)
  )
  FROM handle_trees h CROSS JOIN datum_layout l
  CROSS JOIN LATERAL pg_catalog.regexp_matches(h.tree,$re$\{CONST :consttype (24|2202|2203|2204) [^{}]* :constvalue 4 \[ ([-0-9 ]+) \]$re$,'g') AS m
  CROSS JOIN LATERAL (SELECT pg_catalog.string_to_array(m[2],' ') AS bytes) b
),
bound_targets(source,classid,objid) AS (
  SELECT h.source,'pg_proc'::regclass,m[1]::oid FROM handle_trees h
  CROSS JOIN LATERAL pg_catalog.regexp_matches(h.tree,
    $re$(?:\{FUNCEXPR :funcid|\{AGGREF :aggfnoid|\{WINDOWFUNC :winfnoid|\{TABLESAMPLECLAUSE :tsmhandler| :startInRangeFunc| :endInRangeFunc) ([0-9]+) $re$,'g') AS m
  UNION ALL
  SELECT h.source,'pg_operator'::regclass,m[1]::oid FROM handle_trees h
  CROSS JOIN LATERAL pg_catalog.regexp_matches(h.tree,
    $re$(?:\{(?:OPEXPR|DISTINCTEXPR|NULLIFEXPR|SCALARARRAYOPEXPR) :opno| :(?:eqop|sortop|cycle_mark_neop)) ([0-9]+)(?= )$re$,'g') AS m
  UNION ALL
  SELECT h.source,'pg_operator'::regclass,o.oid::oid FROM handle_trees h
  CROSS JOIN LATERAL pg_catalog.regexp_matches(h.tree,$re$ :opnos \(o ([0-9 ]+)\)$re$,'g') AS m
  CROSS JOIN LATERAL pg_catalog.string_to_table(m[1],' ') AS o(oid)
),
-- Expressions can invoke a routine directly or through an operator.
call_targets(classid,objid,func) AS NOT MATERIALIZED (
  SELECT 'pg_proc'::regclass,oid,oid FROM pg_proc
  UNION ALL SELECT 'pg_operator'::regclass,oid,oprcode::oid FROM pg_operator
),
expression_links AS (
  SELECT s.source,s.classid,s.oid,d.refclassid,k.kind,t.func FROM expression_sources s
  JOIN pg_depend d ON d.classid=s.classid AND d.objid=s.oid
    AND (d.deptype='n' OR (d.deptype='a' AND s.classid IN ('pg_attrdef'::regclass,'pg_policy'::regclass)))
  JOIN call_targets t ON t.classid=d.refclassid AND t.objid=d.refobjid
  CROSS JOIN LATERAL (
    SELECT EXISTS(SELECT FROM object_handles h WHERE h.source=s.source AND h.classid=t.classid AND h.objid=t.objid) AS is_handle
  ) matched
  CROSS JOIN LATERAL (
    SELECT s.kind WHERE (NOT matched.is_handle AND (t.classid<>'pg_proc'::regclass OR t.objid<>s.attached_proc))
      OR EXISTS(SELECT FROM bound_targets b WHERE b.source=s.source AND b.classid=t.classid AND b.objid=t.objid)
    UNION ALL SELECT 'depends-on' WHERE matched.is_handle
  ) k
),
direct_links(source,kind,func) AS (
  SELECT source,kind,func FROM expression_links WHERE classid<>'pg_proc'::regclass
  UNION ALL SELECT 'g'||oid,'executes',tgfoid FROM trg
),
routine_links(caller,callee,kind) AS (
  SELECT oid,func,kind FROM expression_links WHERE classid='pg_proc'::regclass
),
permitted AS (
  SELECT p.oid,n.nspname FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace WHERE p.prokind IN ('f','p')
   AND NOT(n.nspname=ANY($2::text[]))
   -- The recursive arm and ordinary dependency seeds exclude these schemas.
   -- Explicit schema scans and exported trigger attachments can still need them.
   AND (n.nspname NOT IN ('pg_catalog','information_schema') OR n.nspname=ANY($1::text[])
        OR p.oid IN (SELECT tgfoid FROM trg))
   AND NOT EXISTS(SELECT FROM pg_depend x WHERE x.classid='pg_proc'::regclass AND x.objid=p.oid AND x.deptype='e')
),
routine_ids(oid) AS (
  SELECT p.oid FROM permitted p WHERE
    (CASE WHEN $1::text[] IS NULL THEN p.nspname !~ '^pg_' AND p.nspname<>'information_schema'
         ELSE p.nspname=ANY($1) END)
    OR (p.oid IN (SELECT func FROM direct_links) AND (p.nspname NOT IN ('pg_catalog','information_schema') OR p.oid IN (SELECT tgfoid FROM trg)))
  UNION
  SELECT callee.oid FROM routine_ids caller
  JOIN routine_links d ON d.caller=caller.oid
  JOIN permitted callee ON callee.oid=d.callee AND callee.nspname NOT IN ('pg_catalog','information_schema')
),
procs AS (
  SELECT p.*,n.nspname,l.lanname,/*SQL_BODY*/ IS NOT NULL AS has_body
  FROM routine_ids r JOIN pg_proc p ON p.oid=r.oid JOIN pg_namespace n ON n.oid=p.pronamespace JOIN pg_language l ON l.oid=p.prolang
),
shape_roots AS (
  SELECT atttypid AS oid FROM cols
  UNION SELECT unnest(coalesce(proallargtypes,proargtypes::oid[])) FROM procs WHERE lanname IN ('sql','plpgsql')
  UNION SELECT c.reltype FROM rels r JOIN pg_class c USING(oid)
  UNION SELECT prorettype FROM procs
  UNION SELECT t.oid FROM vdeps d JOIN pg_type t ON t.oid=d.refobjid
    WHERE d.refclassid='pg_type'::regclass AND t.typtype IN ('c','d')
  UNION SELECT t.oid FROM pg_type t WHERE t.typname IN (SELECT proname FROM procs)
  UNION SELECT t.oid FROM (
    SELECT unnest(proargtypes::oid[] || provariadic) AS oid FROM catalog_overloads
    UNION ALL SELECT unnest(proargtypes::oid[] || provariadic) FROM procs WHERE lanname NOT IN ('sql','plpgsql')
  ) args JOIN pg_type t USING (oid) WHERE t.typtype IN ('c','d')
),
shape_types(oid) AS (
  SELECT oid FROM shape_roots
  UNION
  SELECT derived.oid FROM shape_types s JOIN pg_type t ON t.oid=s.oid
  CROSS JOIN LATERAL (
    SELECT t.typbasetype AS oid WHERE t.typtype='d'
    UNION ALL SELECT e.oid FROM pg_type e WHERE e.oid=t.typelem AND e.typarray=t.oid
    UNION ALL SELECT t.typarray WHERE t.typarray<>0
  ) derived
),
inherited_row_types(child, parent) AS (
  SELECT s.oid,i.inhparent FROM shape_types s JOIN pg_type t ON t.oid=s.oid
  JOIN pg_inherits i ON i.inhrelid=t.typrelid
  UNION
  SELECT r.child,i.inhparent FROM inherited_row_types r JOIN pg_inherits i ON i.inhrelid=r.parent
),
trigger_contexts AS (
  SELECT t.tgfoid,t.tgoldtable,t.tgnewtable,r.oid AS rel,count(*) OVER (PARTITION BY t.tgfoid) AS attachments
  FROM pg_trigger t JOIN procs p ON p.oid=t.tgfoid LEFT JOIN rels r ON r.oid=t.tgrelid
),
routine_arg_relations AS (
  SELECT p.oid AS routine_oid,array_agg(coalesce('r'||r.oid,'') ORDER BY arg.pos) AS relations
  FROM procs p CROSS JOIN LATERAL unnest(coalesce(p.proallargtypes,p.proargtypes::oid[])) WITH ORDINALITY AS arg(oid,pos)
  JOIN pg_type t ON t.oid=arg.oid LEFT JOIN rels r ON r.oid=t.typrelid GROUP BY p.oid
),
transition_aliases AS (
  -- Keep an unresolved name when any attachment lacks the alias or its owner is unknown.
  SELECT t.tgfoid,a.name,CASE WHEN count(*)=max(t.attachments) AND count(t.rel)=count(*) AND count(DISTINCT t.rel)=1
      THEN 'r'||min(t.rel) ELSE '' END AS relation
  FROM trigger_contexts t CROSS JOIN LATERAL (VALUES (t.tgoldtable),(t.tgnewtable)) a(name)
  WHERE a.name IS NOT NULL GROUP BY t.tgfoid,a.name
),
transition_relations AS MATERIALIZED (
  SELECT tgfoid,jsonb_object_agg(name,relation) AS aliases FROM transition_aliases GROUP BY tgfoid
),
scalar_builtins AS (
  SELECT proname FROM pg_proc WHERE pronamespace='pg_catalog'::regnamespace AND prokind<>'p'
  GROUP BY proname HAVING bool_and(prokind='f' AND NOT proretset)
),
-- Pinned pg_proc entries have OIDs below FirstUnpinnedObjectId and do not
-- appear in pg_depend. Only infer set cardinality for names with no pinned
-- scalar overload.
pinned_set_function_names AS (
  SELECT proname FROM pg_proc WHERE pronamespace='pg_catalog'::regnamespace AND oid<12000
  GROUP BY proname HAVING bool_and(proretset)
),
pinned_aggregate_names AS (
  SELECT DISTINCT proname FROM pg_proc WHERE pronamespace='pg_catalog'::regnamespace AND oid<12000 AND prokind='a'
),
-- Hidden overloads can affect routine resolution or whether a function call
-- changes row counts. These records never enter the exported inventory.
catalog_overloads AS (
  SELECT p.*,n.nspname FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
  WHERE p.oid NOT IN (SELECT oid FROM procs)
    AND (p.proname IN (SELECT proname FROM procs)
      OR p.proname IN (SELECT proname FROM pinned_aggregate_names)
      OR ((p.proretset OR p.prokind='a') AND p.proname IN (SELECT proname FROM scalar_builtins)))
),
call_type_names AS (
  SELECT DISTINCT t.typname FROM (
    SELECT unnest(proargtypes) AS oid FROM catalog_overloads
    UNION SELECT unnest(proargtypes) FROM procs
    UNION SELECT oid FROM shape_types
    UNION SELECT oid FROM pg_type WHERE typnamespace='pg_catalog'::regnamespace
    UNION SELECT castsource FROM pg_cast
  ) args JOIN pg_type t USING(oid)
),
analysis_metadata AS (
  SELECT EXISTS (SELECT FROM rels WHERE relkind IN ('v','m'))
      OR EXISTS (SELECT FROM trg WHERE tgqual IS NOT NULL)
      OR EXISTS (SELECT FROM policies)
      OR EXISTS (SELECT FROM idx WHERE pg_catalog.strpos(sql, '.*') > 0)
      OR EXISTS (SELECT FROM cons WHERE contype='x')
      OR EXISTS (SELECT FROM procs WHERE lanname IN ('sql','plpgsql')) AS needed
),
analysis_inventory(category,data) AS (
  SELECT 'catalog_overload',jsonb_build_object('id','f'||oid,'schema',nspname,'name',proname,'kind',prokind,'visible',pg_function_is_visible(oid),
    'inputTypes',proargtypes::text,'inputCount',pronargs,'defaultCount',pronargdefaults,'argModes',proargmodes,'argNames',proargnames,
    'returnType',prorettype::text,'variadicType',nullif(provariadic,0)::text,'setReturning',proretset,'aggregate',prokind='a')
    FROM catalog_overloads WHERE (SELECT needed FROM analysis_metadata)
  UNION ALL SELECT 'call_type',jsonb_build_object('schema',n.nspname,'name',t.typname,'oid',t.oid::text,'visible',pg_type_is_visible(t.oid),
    'stringType',t.typcategory='S','castTarget',t.typisdefined AND t.typrelid=0)
    FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
    WHERE (SELECT needed FROM analysis_metadata) AND t.typname IN (SELECT typname FROM call_type_names)
  UNION ALL SELECT 'explicit_cast',jsonb_build_object('source',castsource::text,'target',casttarget::text,'method',castmethod)
    FROM pg_cast WHERE (SELECT needed FROM analysis_metadata)
  UNION ALL SELECT 'scalar_builtin_function',to_jsonb(proname) FROM scalar_builtins WHERE (SELECT needed FROM analysis_metadata)
  UNION ALL SELECT 'pinned_set_function',to_jsonb(proname) FROM pinned_set_function_names WHERE (SELECT needed FROM analysis_metadata)
  UNION ALL SELECT 'type_shape',jsonb_build_object('oid',t.oid::text,'relation','r'||r.oid,'element',element.oid::text,
    'base',nullif(t.typbasetype,0)::text,'array',nullif(t.typarray,0)::text,'composite',t.typtype='c',
    'fields',CASE WHEN t.typtype='c' AND r.oid IS NULL THEN (
      SELECT jsonb_agg(jsonb_build_object('name',a.attname,'typeOID',a.atttypid::text) ORDER BY a.attnum)
      FROM pg_attribute a WHERE a.attrelid=t.typrelid AND a.attnum>0 AND NOT a.attisdropped
    ) END)
    FROM shape_types s JOIN pg_type t ON t.oid=s.oid LEFT JOIN rels r ON r.oid=t.typrelid
    LEFT JOIN pg_type element ON element.oid=t.typelem AND element.typarray=t.oid
    WHERE (SELECT needed FROM analysis_metadata)
      AND (element.oid IS NOT NULL OR t.typtype IN ('c','d') OR t.typarray<>0)
  UNION ALL SELECT 'inherited_row_type',jsonb_build_object('child',r.child::text,'parent',c.reltype::text)
    FROM inherited_row_types r JOIN pg_class c ON c.oid=r.parent
    WHERE (SELECT needed FROM analysis_metadata) AND c.reltype<>0
  UNION ALL SELECT 'implicit_row_cast',jsonb_build_object('source',c.castsource::text,'target',c.casttarget::text)
    FROM shape_types s JOIN pg_type t ON t.oid=s.oid JOIN pg_cast c ON c.castsource=t.oid
    WHERE (SELECT needed FROM analysis_metadata) AND t.typtype='c' AND c.castcontext='i'
),
-- Keep relation-level dependencies when no more specific column dependency exists.
relation_refs(source,kind,rel,att) AS (
  SELECT 'r'||v.ev_class,'selects',v.refobjid,v.refobjsubid FROM vdeps v WHERE v.refclassid='pg_class'::regclass
  UNION ALL SELECT 'p'||oid,'reads',refobjid,refobjsubid FROM policy_deps WHERE refclassid='pg_class'::regclass
  UNION ALL SELECT i.source,'reads',d.refobjid,d.refobjsubid FROM expression_indexes i JOIN pg_depend d
    ON d.classid='pg_class'::regclass AND d.objid=i.oid AND d.refclassid='pg_class'::regclass
      AND d.refobjid<>i.indrelid AND d.refobjsubid>0 AND d.deptype='n'
  UNION ALL SELECT 'k'||k.oid,CASE WHEN d.refobjsubid=0 THEN 'depends-on' ELSE 'reads' END,d.refobjid,d.refobjsubid
    FROM cons k JOIN pg_depend d
    ON d.classid='pg_constraint'::regclass AND d.objid=k.oid AND d.refclassid='pg_class'::regclass
      AND d.refobjid<>k.conrelid AND d.refobjsubid>=0 AND d.deptype='n' WHERE k.contype='c'
  UNION ALL SELECT 'g'||a.trigger_oid,'reads',d.refobjid,d.refobjsubid FROM trigger_ancestors a
    JOIN pg_trigger original ON original.oid=a.ancestor_oid
    JOIN pg_depend d ON d.classid='pg_trigger'::regclass AND d.objid=original.oid AND d.refclassid='pg_class'::regclass
      AND d.refobjid<>original.tgrelid AND d.refobjsubid>0 AND d.deptype='n'
    WHERE a.parent_oid=0
  UNION ALL SELECT 'f'||p.oid,'depends-on',d.refobjid,d.refobjsubid FROM procs p JOIN pg_depend d
    ON d.classid='pg_proc'::regclass AND d.objid=p.oid AND d.refclassid='pg_class'::regclass AND d.deptype='n'
    WHERE p.has_body OR p.pronargdefaults>0
),
precise_refs AS (
  SELECT source,kind,rel,greatest(att,0) AS att,max(greatest(att,0)) OVER (PARTITION BY source,kind,rel) AS max_att
  FROM relation_refs JOIN rels ON rel=rels.oid
),
index_attributes AS (
  SELECT i.source,i.oid,i.indrelid,k.att,k.pos<=i.indnkeyatts AS is_key
  FROM expression_indexes i CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(att,pos) WHERE k.att>0
),
index_reads AS (
  -- Each distinct plain attribute records one automatic dependency. Expression
  -- and predicate references record additional dependencies on the same column.
  SELECT i.source,i.indrelid,d.refobjsubid AS att FROM expression_indexes i JOIN pg_depend d
    ON d.classid='pg_class'::regclass AND d.objid=i.oid AND d.refclassid='pg_class'::regclass
      AND d.refobjid=i.indrelid AND d.refobjsubid>0 AND d.deptype='a'
  GROUP BY i.source,i.oid,i.indrelid,d.refobjsubid
  HAVING count(*)>CASE WHEN EXISTS(SELECT FROM index_attributes k WHERE k.oid=i.oid AND k.att=d.refobjsubid) THEN 1 ELSE 0 END
),
edges(kind,source,target) AS (
  SELECT kind,source,CASE WHEN att=0 THEN 'r'||rel ELSE 'c'||rel||'_'||att END FROM precise_refs WHERE att>0 OR max_att=0
  UNION SELECT d.kind,d.source,'i'||i.oid FROM relation_refs d JOIN idx i ON i.oid=d.rel AND d.att=0
  UNION SELECT d.kind,d.source,'f'||d.func FROM direct_links d JOIN procs p ON p.oid=d.func
  UNION SELECT d.kind,'f'||p.oid,'f'||callee.oid FROM procs p JOIN routine_links d ON d.caller=p.oid
    JOIN procs callee ON callee.oid=d.callee
  UNION SELECT 'default','c'||a.adrelid||'_'||a.adnum,CASE WHEN a.refobjsubid>0 THEN 'c'||r.oid||'_'||a.refobjsubid ELSE 'r'||r.oid END
    FROM defaults a JOIN rels r ON r.oid=a.refobjid WHERE a.refclassid='pg_class'::regclass
  UNION SELECT 'default','c'||a.adrelid||'_'||a.adnum,'i'||i.oid
    FROM defaults a JOIN idx i ON i.oid=a.refobjid AND a.refobjsubid=0 WHERE a.refclassid='pg_class'::regclass
  UNION SELECT 'constrains','k'||k.oid,'c'||k.conrelid||'_'||att FROM cons k CROSS JOIN LATERAL unnest(k.conkey) att WHERE k.contype<>'f' AND att>0
  UNION SELECT 'constrains','k'||k.oid,'c'||c.attrelid||'_'||c.attnum FROM cons k
    JOIN cols c ON c.attrelid=k.conrelid WHERE k.contype='c' AND 0=ANY(k.conkey)
  UNION SELECT 'depends-on','k'||k.oid,'c'||k.conrelid||'_'||c.att FROM cons k
    JOIN pg_index i ON i.indexrelid=k.conindid CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS c(att,pos)
    WHERE k.contype IN ('p','u','x') AND c.pos>i.indnkeyatts AND c.att>0
  UNION SELECT 'update-of','g'||t.oid,'c'||t.tgrelid||'_'||att FROM trg t CROSS JOIN LATERAL unnest(t.tgattr) att
  UNION SELECT 'reads','g'||t.oid,'c'||t.attrelid||'_'||t.attnum FROM trigger_reads t
  UNION SELECT CASE WHEN k.is_key THEN 'indexes' ELSE 'depends-on' END,k.source,'c'||k.indrelid||'_'||k.att
    FROM index_attributes k JOIN idx i ON i.oid=k.oid
  UNION SELECT 'reads',source,'c'||indrelid||'_'||att FROM index_reads
),
objects(id,schema,name,kind,parent,detail,sql) AS (
  SELECT 'r'||r.oid,r.nspname,r.relname,CASE r.relkind WHEN 'f' THEN 'foreign' WHEN 'm' THEN 'matview' WHEN 'v' THEN 'view' ELSE 'table' END,
    NULL::text,NULL::text,CASE WHEN r.relkind IN ('v','m') THEN pg_get_viewdef(r.oid,true) END FROM rels r
  UNION ALL SELECT 'k'||oid,nspname,conname,'constraint','r'||conrelid,pg_get_constraintdef(oid,true),NULL FROM cons WHERE contype<>'f'
  -- Read the flags through JSON because PostgreSQL 16 and 17 lack these columns.
  UNION ALL SELECT id,nspname,conname,'constraint','r'||conrelid,
    CASE WHEN to_jsonb(f)->>'conperiod'='true' OR to_jsonb(f)->>'conenforced'='false'
      THEN pg_get_constraintdef(oid,true) ELSE 'FOREIGN KEY' END,NULL FROM fk f
  UNION ALL SELECT 'i'||oid,nspname,relname,'index','r'||indrelid,NULL,sql FROM idx
  UNION ALL SELECT 'p'||oid,nspname,polname,'policy','r'||polrelid,NULL,
    format('CREATE POLICY %I ON %I.%I AS %s FOR %s TO %s',polname,nspname,relname,
      CASE WHEN polpermissive THEN 'PERMISSIVE' ELSE 'RESTRICTIVE' END,
      CASE polcmd WHEN '*' THEN 'ALL' WHEN 'r' THEN 'SELECT' WHEN 'a' THEN 'INSERT' WHEN 'w' THEN 'UPDATE' WHEN 'd' THEN 'DELETE' END,
      (SELECT string_agg(CASE WHEN role_id=0 THEN 'PUBLIC' ELSE quote_ident(pg_get_userbyid(role_id)) END, ', ' ORDER BY pos)
       FROM unnest(polroles) WITH ORDINALITY AS roles(role_id,pos)))
    || coalesce(' USING ('||pg_get_expr(polqual,polrelid)||')','')
    || coalesce(' WITH CHECK ('||pg_get_expr(polwithcheck,polrelid)||')','') FROM policies
  UNION ALL SELECT 'g'||oid,nspname,tgname,'trigger','r'||tgrelid,
    concat_ws(' ',CASE WHEN tgtype&2<>0 THEN 'BEFORE' WHEN tgtype&64<>0 THEN 'INSTEAD OF' ELSE 'AFTER' END,
      concat_ws(' OR ',CASE WHEN tgtype&4<>0 THEN 'INSERT' END,CASE WHEN tgtype&8<>0 THEN 'DELETE' END,
        CASE WHEN tgtype&16<>0 THEN 'UPDATE' END,CASE WHEN tgtype&32<>0 THEN 'TRUNCATE' END),
      CASE WHEN tgtype&1<>0 THEN 'ROW' ELSE 'STATEMENT' END),CASE WHEN tgqual IS NOT NULL THEN pg_get_triggerdef(oid) END FROM trg
), metadata(category,data) AS (
SELECT 'object' AS category, jsonb_build_object('id',id,'schema',schema,'name',name,'kind',kind,'parentId',parent,'detail',detail,'sql',sql) AS data FROM objects
UNION ALL SELECT DISTINCT CASE WHEN c.relnamespace='pg_catalog'::regnamespace THEN 'catalog_relation' ELSE 'hidden_relation' END,
  to_jsonb(c.relname) FROM pg_class c
  WHERE c.relname IN (SELECT relname FROM rels) AND NOT EXISTS(SELECT FROM rels r WHERE r.oid=c.oid)
UNION ALL SELECT 'rowtype_relation',jsonb_build_object('name',t.typname,'schema',n.nspname,'relation',coalesce('r'||r.oid,''))
  FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
  LEFT JOIN rels r ON r.oid=t.typrelid AND t.typtype='c'
  WHERE EXISTS (SELECT FROM procs WHERE lanname='plpgsql')
    AND t.typname IN (SELECT relname FROM rels)
UNION ALL SELECT category,data FROM analysis_inventory
UNION ALL SELECT 'visible_relation', jsonb_build_object('id','r'||oid,'name',relname) FROM rels WHERE pg_table_is_visible(oid)
UNION ALL SELECT DISTINCT 'set_returning_operator',to_jsonb(o.oprname)
  FROM pg_operator o JOIN pg_proc p ON p.oid=o.oprcode WHERE p.proretset
UNION ALL SELECT DISTINCT 'scalar_range_shadow',jsonb_build_object('id',d.source,'name',p.proname,'schema',n.nspname,
  'visible',pg_function_is_visible(p.oid),'inputCount',p.pronargs,'defaultCount',p.pronargdefaults)
  FROM expression_links d JOIN pg_proc p ON p.oid=d.func JOIN pg_namespace n ON n.oid=p.pronamespace
  WHERE d.classid='pg_rewrite'::regclass AND d.refclassid='pg_proc'::regclass AND d.kind='calls'
    AND NOT p.proretset AND p.proname IN (SELECT proname FROM pinned_set_function_names)
-- Built-in generate_series overloads are pinned, so only a recorded call can
-- explain a non-builtin invocation in the view.
UNION ALL SELECT DISTINCT 'series_overload_view',jsonb_build_object('id',d.source,'schema',n.nspname,
  'inputCount',p.pronargs,'defaultCount',p.pronargdefaults)
  FROM expression_links d JOIN pg_proc p ON p.oid=d.func
  JOIN pg_namespace n ON n.oid=p.pronamespace
  WHERE d.classid='pg_rewrite'::regclass AND d.refclassid='pg_proc'::regclass AND d.kind='calls' AND p.proname='generate_series'
-- Whole-row Vars have attribute zero. Match the parent's composite type so a
-- derived row or a different table in a policy cannot expand the parent.
UNION ALL SELECT 'whole_predicate',jsonb_build_object('id',s.source)
  FROM (
    SELECT 'p'||oid AS source,polrelid AS parent,pg_catalog.concat_ws(' ',polqual,polwithcheck) AS tree FROM policies
    UNION ALL SELECT 'g'||a.trigger_oid,t.tgrelid,t.tgqual::text FROM trigger_ancestors a
      JOIN pg_trigger t ON t.oid=a.ancestor_oid WHERE a.parent_oid=0
    UNION ALL SELECT e.source,e.indrelid,pg_catalog.concat_ws(' ',i.indexprs,i.indpred)
      FROM expression_indexes e JOIN pg_index i ON i.indexrelid=e.oid
      WHERE i.indexprs IS NOT NULL OR i.indpred IS NOT NULL
  ) s JOIN pg_class c ON c.oid=s.parent
  WHERE pg_catalog.strpos(s.tree,' :varattno 0 :vartype '||c.reltype||' ')>0
UNION ALL SELECT 'routine',jsonb_build_object('id','f'||oid,'schema',nspname,'name',proname,'args',pg_get_function_identity_arguments(oid),
  'inputCount',pronargs,'defaultCount',pronargdefaults,'argModes',proargmodes,'argNames',proargnames,
  'argRelations',coalesce(args.relations,ARRAY[]::text[]),
  'argTypes',CASE WHEN lanname IN ('sql','plpgsql') THEN ARRAY(
    SELECT arg.oid::text FROM unnest(coalesce(proallargtypes,proargtypes::oid[])) WITH ORDINALITY AS arg(oid,pos) ORDER BY arg.pos
  ) END,
  'transitionRelations',(SELECT a.aliases FROM transition_relations a WHERE a.tgfoid=procs.oid),
  'inputTypes',proargtypes::text,'visible',pg_function_is_visible(oid),
  -- Match the GUC identifier scanner's whitespace and UTF-8 case folding.
  'searchPath',(SELECT ARRAY(
    SELECT (CASE WHEN m[1] IS NULL THEN translate(m[2],'ABCDEFGHIJKLMNOPQRSTUVWXYZ','abcdefghijklmnopqrstuvwxyz')
      ELSE replace(m[1],'""','"') END)::pg_catalog.name::text
    FROM regexp_matches(o.option_value COLLATE pg_catalog."C",
      E'"((?:[^"]|"")*)"|([^", \t\n\r\f/*SEARCH_PATH_EXTRA_SPACE*/][^, \t\n\r\f/*SEARCH_PATH_EXTRA_SPACE*/]*)','g') WITH ORDINALITY AS token(m,pos)
    ORDER BY pos
  ) FROM pg_options_to_table(proconfig) o WHERE o.option_name='search_path'),
  'variableConflict',(SELECT o.option_value FROM pg_options_to_table(proconfig) o
    WHERE lower(o.option_name COLLATE pg_catalog."C")='plpgsql.variable_conflict'),
  'returnType',prorettype::text,'variadicType',nullif(provariadic,0)::text,'setReturning',proretset,'aggregate',prokind='a',
  'returns',format_type(prorettype,NULL),'body',prosrc,'language',lanname,'kind',prokind,'hasSQLBody',has_body,
  'definition',CASE WHEN lanname IN ('sql','plpgsql') THEN pg_get_functiondef(oid) END) FROM procs LEFT JOIN routine_arg_relations args ON args.routine_oid=procs.oid
UNION ALL SELECT 'edge',jsonb_build_object('id',f.id||':'||(k.pos-1),'kind','fk','source','c'||f.conrelid||'_'||k.att,
  'target','c'||f.confrelid||'_'||f.confkey[k.pos],'constraintId',f.id,'position',k.pos,'provenance','catalog')
  FROM fk f CROSS JOIN LATERAL unnest(f.conkey) WITH ORDINALITY AS k(att,pos)
), column_lines AS (
  -- Keep the positional layouts in sync with Rows::add_json in Rust.
  SELECT json_build_array('c'||attrelid||'_'||attnum,'r'||attrelid,attname,typename,attnum,atttypid::text)::text AS line,
    row_number() OVER () AS ordinal FROM cols
), edge_lines AS (
  SELECT json_build_array(kind||'|'||source||'|'||target,source,target,kind,'catalog'::text)::text AS line,
    row_number() OVER () AS ordinal FROM edges
)
SELECT category,data::text FROM metadata
-- JSON escapes embedded newlines, so a literal newline separates complete rows.
-- The capture sorts columns and relationships after decoding.
UNION ALL (SELECT 'column_batch',string_agg(line,E'\n') FROM column_lines
  GROUP BY (ordinal-1)/128)
UNION ALL (SELECT 'edge_batch',string_agg(line,E'\n') FROM edge_lines
  GROUP BY (ordinal-1)/128)
