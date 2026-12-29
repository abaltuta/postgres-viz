use super::{Mode, Resolver};

/// Reclassify an exact catalog dependency as a read or a write. PostgreSQL may
/// store only column dependencies for a table that also has a table-wide use.
pub(super) fn origin(a: &mut Resolver, target: &str) -> Option<&'static str> {
    if a.mode != Mode::Standard {
        return Some("parsed");
    }
    if let Some(id) = a.catalog_deps.get(target) {
        a.result.removed_edge_ids.insert((*id).into());
        Some("catalog")
    } else {
        a.catalog_relations.contains(target).then_some("parsed")
    }
}

pub(super) fn read(
    a: &mut Resolver,
    id: &str,
    parent: &str,
    whole: bool,
    parameter: bool,
) -> Option<&'static str> {
    if let Some(origin) = origin(a, id) {
        return Some(origin);
    }
    if whole && a.catalog_relations.contains(parent) {
        if a.catalog_deps.contains_key(parent) {
            a.whole_rows.insert(parent.into());
        }
        return Some("parsed");
    }
    parameter.then_some("parsed")
}

pub(super) fn keep_table(a: &Resolver, kind: &str, id: &str) -> bool {
    !a.precise.contains(&(kind.into(), id.into()))
        || (a.mode == Mode::Standard && kind == "reads" && a.whole_rows.contains(id))
}
