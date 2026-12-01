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
  SELECT i.indexrelid AS oid,i.indrelid,i.indkey,i.indnkeyatts,c.relname,r.nspname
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
-- Catalog references that bring routines from outside the requested schemas into scope.
expression_refs(source,kind,classid,objid) AS (
  SELECT 'r'||ev_class,'calls',refclassid,refobjid FROM vdeps
  UNION ALL SELECT 'p'||oid,'calls',refclassid,refobjid FROM policy_deps
  UNION ALL SELECT 'g'||a.trigger_oid,'calls',d.refclassid,d.refobjid FROM trigger_ancestors a
    JOIN pg_trigger original ON original.oid=a.ancestor_oid
    JOIN pg_depend d ON d.classid='pg_trigger'::regclass AND d.objid=original.oid
      AND d.deptype='n' AND NOT(d.refclassid='pg_proc'::regclass AND d.refobjid=original.tgfoid)
    WHERE a.parent_oid=0
  UNION ALL SELECT 'c'||adrelid||'_'||adnum,'default',refclassid,refobjid FROM defaults
  UNION ALL SELECT 'k'||k.oid,'calls',d.refclassid,d.refobjid FROM cons k JOIN pg_depend d
    ON d.classid='pg_constraint'::regclass AND d.objid=k.oid AND d.deptype='n' WHERE k.contype<>'f'
  UNION ALL SELECT i.source,'calls',d.refclassid,d.refobjid FROM expression_indexes i JOIN pg_depend d
    ON d.classid='pg_class'::regclass AND d.objid=i.oid AND d.deptype='n'
),
-- Expressions can invoke a routine directly or through an operator.
call_targets(classid,objid,func) AS NOT MATERIALIZED (
  SELECT 'pg_proc'::regclass,oid,oid FROM pg_proc
  UNION ALL SELECT 'pg_operator'::regclass,oid,oprcode::oid FROM pg_operator
),
direct_calls(source,kind,func) AS (
  SELECT r.source,r.kind,t.func FROM expression_refs r JOIN call_targets t USING(classid,objid)
  UNION ALL SELECT 'g'||oid,'executes',tgfoid FROM trg
),
routine_calls(caller,callee) AS (
  SELECT p.oid,t.func FROM pg_proc p JOIN pg_depend d
    ON d.classid='pg_proc'::regclass AND d.objid=p.oid AND d.deptype='n'
  JOIN call_targets t ON t.classid=d.refclassid AND t.objid=d.refobjid
  WHERE (/*HAS_SQL_BODY*/ OR p.pronargdefaults>0)
    AND NOT(d.refclassid='pg_proc'::regclass AND d.refobjid=p.prosupport)
),
permitted AS (
  SELECT p.oid,n.nspname FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace WHERE p.prokind IN ('f','p')
   AND NOT(n.nspname=ANY($2::text[]))
   AND NOT EXISTS(SELECT FROM pg_depend x WHERE x.classid='pg_proc'::regclass AND x.objid=p.oid AND x.deptype='e')
),
routine_ids(oid) AS (
  SELECT p.oid FROM permitted p WHERE
    (CASE WHEN $1::text[] IS NULL THEN p.nspname !~ '^pg_' AND p.nspname<>'information_schema'
         ELSE p.nspname=ANY($1) END)
    OR (p.oid IN (SELECT func FROM direct_calls) AND (p.nspname NOT IN ('pg_catalog','information_schema') OR p.oid IN (SELECT tgfoid FROM trg)))
  UNION
  SELECT callee.oid FROM routine_ids caller
  JOIN routine_calls d ON d.caller=caller.oid
  JOIN permitted callee ON callee.oid=d.callee AND callee.nspname NOT IN ('pg_catalog','information_schema')
),
procs AS (
  SELECT p.*,n.nspname,l.lanname,/*HAS_SQL_BODY*/ AS has_body
  FROM routine_ids r JOIN pg_proc p ON p.oid=r.oid JOIN pg_namespace n ON n.oid=p.pronamespace JOIN pg_language l ON l.oid=p.prolang
),
shape_roots AS (
  SELECT atttypid AS oid FROM cols
  UNION SELECT unnest(coalesce(proallargtypes,proargtypes::oid[])) FROM procs WHERE lanname='sql'
),
shape_types(oid) AS (
  SELECT oid FROM shape_roots
  UNION
  SELECT CASE WHEN t.typtype='d' THEN t.typbasetype ELSE element.oid END
  FROM shape_types s JOIN pg_type t ON t.oid=s.oid
  LEFT JOIN pg_type element ON element.oid=t.typelem AND element.typarray=t.oid
  WHERE t.typtype='d' OR element.oid IS NOT NULL
),
trigger_contexts AS (
  SELECT t.tgfoid,t.tgoldtable,t.tgnewtable,r.oid AS rel,count(*) OVER (PARTITION BY t.tgfoid) AS attachments
  FROM pg_trigger t JOIN procs p ON p.oid=t.tgfoid LEFT JOIN rels r ON r.oid=t.tgrelid
),
transition_aliases AS (
  -- Keep an unresolved name when any attachment lacks the alias or its owner is unknown.
  SELECT t.tgfoid,a.name,CASE WHEN count(*)=max(t.attachments) AND count(t.rel)=count(*) AND count(DISTINCT t.rel)=1
      THEN 'r'||min(t.rel) ELSE '' END AS relation
  FROM trigger_contexts t CROSS JOIN LATERAL (VALUES (t.tgoldtable),(t.tgnewtable)) a(name)
  WHERE a.name IS NOT NULL GROUP BY t.tgfoid,a.name
),
transition_relations AS (
  SELECT tgfoid,jsonb_object_agg(name,relation) AS aliases FROM transition_aliases GROUP BY tgfoid
),
-- Only retain catalog names and argument types that can compete with a
-- captured name. These records never enter the exported inventory.
catalog_overloads AS (
  SELECT p.*,n.nspname FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
  WHERE p.proname IN (SELECT proname FROM procs) AND p.oid NOT IN (SELECT oid FROM procs)
),
competing_type_names AS (
  SELECT DISTINCT t.typname FROM (
    SELECT unnest(proargtypes) AS oid FROM catalog_overloads
    UNION SELECT unnest(proargtypes) FROM procs WHERE proname IN (
      SELECT proname FROM catalog_overloads UNION ALL SELECT proname FROM procs GROUP BY proname HAVING count(*)>1)
  ) args JOIN pg_type t USING(oid)
),
-- Keep relation-level dependencies when no more specific column dependency exists.
relation_refs(source,kind,rel,att) AS (
  SELECT 'r'||v.ev_class,'selects',v.refobjid,v.refobjsubid FROM vdeps v WHERE v.refclassid='pg_class'::regclass
  UNION ALL SELECT 'p'||oid,'reads',refobjid,refobjsubid FROM policy_deps WHERE refclassid='pg_class'::regclass
  UNION ALL SELECT 'f'||p.oid,'depends-on',d.refobjid,d.refobjsubid FROM procs p JOIN pg_depend d
    ON d.classid='pg_proc'::regclass AND d.objid=p.oid AND d.refclassid='pg_class'::regclass AND d.deptype='n' WHERE p.has_body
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
  UNION SELECT d.kind,d.source,'f'||d.func FROM direct_calls d JOIN procs p ON p.oid=d.func
  UNION SELECT 'calls','f'||p.oid,'f'||callee.oid FROM procs p JOIN routine_calls d ON d.caller=p.oid
    JOIN procs callee ON callee.oid=d.callee
  UNION SELECT 'default','c'||a.adrelid||'_'||a.adnum,CASE WHEN a.refobjsubid>0 THEN 'c'||r.oid||'_'||a.refobjsubid ELSE 'r'||r.oid END
    FROM defaults a JOIN rels r ON r.oid=a.refobjid WHERE a.refclassid='pg_class'::regclass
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
  SELECT 'r'||oid,nspname,relname,CASE relkind WHEN 'f' THEN 'foreign' WHEN 'm' THEN 'matview' WHEN 'v' THEN 'view' ELSE 'table' END,
    NULL::text,NULL::text,CASE WHEN relkind IN ('v','m') THEN pg_get_viewdef(oid,true) END FROM rels
  UNION ALL SELECT 'k'||oid,nspname,conname,'constraint','r'||conrelid,pg_get_constraintdef(oid,true),NULL FROM cons WHERE contype<>'f'
  -- Read the flags through JSON because PostgreSQL 16 and 17 lack these columns.
  UNION ALL SELECT id,nspname,conname,'constraint','r'||conrelid,
    CASE WHEN to_jsonb(f)->>'conperiod'='true' OR to_jsonb(f)->>'conenforced'='false'
      THEN pg_get_constraintdef(oid,true) ELSE 'FOREIGN KEY' END,NULL FROM fk f
  UNION ALL SELECT 'i'||oid,nspname,relname,'index','r'||indrelid,NULL,pg_get_indexdef(oid,0,true) FROM idx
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
)
SELECT 'object' AS category, jsonb_build_object('id',id,'schema',schema,'name',name,'kind',kind,'parentId',parent,'detail',detail,'sql',sql) AS data FROM objects
UNION ALL SELECT DISTINCT CASE WHEN c.relnamespace='pg_catalog'::regnamespace THEN 'catalog_relation' ELSE 'hidden_relation' END,
  to_jsonb(c.relname) FROM pg_class c
  WHERE c.relname IN (SELECT relname FROM rels) AND NOT EXISTS(SELECT FROM rels r WHERE r.oid=c.oid)
UNION ALL SELECT 'rowtype_relation',jsonb_build_object('name',t.typname,'schema',n.nspname,'relation',coalesce('r'||r.oid,''))
  FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
  LEFT JOIN rels r ON r.oid=t.typrelid AND t.typtype='c'
  WHERE t.typname IN (SELECT relname FROM rels)
UNION ALL SELECT 'catalog_overload',jsonb_build_object('id','f'||oid,'schema',nspname,'name',proname,'kind',prokind,'visible',pg_function_is_visible(oid),
  'inputTypes',proargtypes::text,'inputCount',pronargs,'defaultCount',pronargdefaults,'argModes',proargmodes,'argNames',proargnames)
  FROM catalog_overloads
UNION ALL SELECT 'call_type',jsonb_build_object('schema',n.nspname,'name',t.typname,'oid',t.oid::text,'visible',pg_type_is_visible(t.oid))
  FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace WHERE t.typname IN (SELECT typname FROM competing_type_names)
UNION ALL SELECT 'visible_relation', jsonb_build_object('id','r'||oid,'name',relname) FROM rels WHERE pg_table_is_visible(oid)
-- Built-in generate_series overloads are pinned, so a recorded routine
-- dependency with this name can explain a non-builtin call in the view.
UNION ALL SELECT DISTINCT 'series_overload_view',jsonb_build_object('id','r'||d.ev_class,'schema',n.nspname,
  'inputCount',p.pronargs,'defaultCount',p.pronargdefaults,'argModes',p.proargmodes,'argNames',p.proargnames)
  FROM vdeps d JOIN pg_proc p ON d.refclassid='pg_proc'::regclass AND d.refobjid=p.oid
  JOIN pg_namespace n ON n.oid=p.pronamespace
  WHERE p.proname='generate_series'
UNION ALL SELECT 'type_shape',jsonb_build_object('oid',t.oid::text,'relation','r'||r.oid,'element',element.oid::text,'base',nullif(t.typbasetype,0)::text)
  FROM shape_types s JOIN pg_type t ON t.oid=s.oid LEFT JOIN rels r ON r.oid=t.typrelid
  LEFT JOIN pg_type element ON element.oid=t.typelem AND element.typarray=t.oid
  WHERE r.oid IS NOT NULL OR element.oid IS NOT NULL OR t.typtype='d'
UNION ALL SELECT 'column',jsonb_build_object('id','c'||attrelid||'_'||attnum,'objectId','r'||attrelid,'name',attname,'type',typename,'typeOID',atttypid::text,'position',attnum) FROM cols
UNION ALL SELECT 'constraint_index',jsonb_build_object('id','k'||k.oid,'sql',pg_get_indexdef(i.indexrelid,0,true))
  FROM cons k JOIN pg_index i ON i.indexrelid=k.conindid
  WHERE k.contype='x' AND (i.indexprs IS NOT NULL OR i.indpred IS NOT NULL)
UNION ALL SELECT 'routine',jsonb_build_object('id','f'||oid,'schema',nspname,'name',proname,'args',pg_get_function_identity_arguments(oid),
  'inputCount',pronargs,'defaultCount',pronargdefaults,'argModes',proargmodes,'argNames',proargnames,
  'argRelations',ARRAY(
    SELECT coalesce('r'||r.oid,'')
    FROM unnest(coalesce(proallargtypes,proargtypes::oid[])) WITH ORDINALITY AS arg(oid,pos)
    JOIN pg_type t ON t.oid=arg.oid LEFT JOIN rels r ON r.oid=t.typrelid ORDER BY arg.pos
  ),
  'argTypes',CASE WHEN lanname='sql' THEN ARRAY(
    SELECT arg.oid::text FROM unnest(coalesce(proallargtypes,proargtypes::oid[])) WITH ORDINALITY AS arg(oid,pos) ORDER BY arg.pos
  ) END,
  'transitionRelations',(SELECT a.aliases FROM transition_relations a WHERE a.tgfoid=procs.oid),
  'inputTypes',proargtypes::text,'visible',pg_function_is_visible(oid),
  'searchPath',(SELECT ARRAY(
    SELECT CASE WHEN m[1] IS NULL THEN lower(m[2]) ELSE replace(m[1],'""','"') END
    FROM regexp_matches(o.option_value,'"((?:[^"]|"")*)"|([^",[:space:]]+)','g') WITH ORDINALITY AS token(m,pos)
    ORDER BY pos
  ) FROM pg_options_to_table(proconfig) o WHERE o.option_name='search_path'),
  'variableConflict',(SELECT o.option_value FROM pg_options_to_table(proconfig) o
    WHERE lower(o.option_name COLLATE pg_catalog."C")='plpgsql.variable_conflict'),
  'returns',format_type(prorettype,NULL),'body',prosrc,'language',lanname,'kind',prokind,'hasSQLBody',has_body,
  'definition',CASE WHEN lanname IN ('sql','plpgsql') THEN pg_get_functiondef(oid) END) FROM procs
UNION ALL SELECT 'edge',jsonb_build_object('id',kind||'|'||source||'|'||target,'kind',kind,'source',source,'target',target,'provenance','catalog') FROM edges
UNION ALL SELECT 'edge',jsonb_build_object('id',f.id||':'||(k.pos-1),'kind','fk','source','c'||f.conrelid||'_'||k.att,
  'target','c'||f.confrelid||'_'||f.confkey[k.pos],'constraintId',f.id,'position',k.pos,'provenance','catalog')
  FROM fk f CROSS JOIN LATERAL unnest(f.conkey) WITH ORDINALITY AS k(att,pos)
