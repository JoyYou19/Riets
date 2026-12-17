use ahash::HashMap;

use crate::GraphError;

/// Number of a relation type, e.g. ACTED_IN = 0, SUPPLIED_BY = 1. Edges store this instead of
/// the name, so an edge stays small and type checks are integer compares.
pub type RelationId = u16;

/// Relation type names and their numbers. Numbers are given out in order and never reused,
/// so a number means the same name for the whole life of the store.
#[derive(Debug, Default)]
pub struct RelationTable {
    id_by_name: HashMap<Box<str>, RelationId>,
    name_by_id: Vec<Box<str>>,
}

impl RelationTable {
    /// How many relation types fit in a `RelationId`.
    pub const MAXIMUM_RELATIONS: usize = RelationId::MAX as usize + 1;

    /// The number of `name`, giving it the next free number the first time it's seen.
    pub fn id_or_insert(&mut self, name: &str) -> Result<RelationId, GraphError> {
        if name.is_empty() {
            return Err(GraphError::EmptyRelationType);
        }
        if let Some(existing_id) = self.id_by_name.get(name) {
            return Ok(*existing_id);
        }
        let new_id = RelationId::try_from(self.name_by_id.len()).ok().ok_or(
            GraphError::TooManyRelationTypes {
                maximum: Self::MAXIMUM_RELATIONS,
            },
        )?;
        self.name_by_id.push(name.into());
        self.id_by_name.insert(name.into(), new_id);
        Ok(new_id)
    }

    /// The number of `name` if it's known. Reads use this: an unknown type has no edges.
    pub fn id_of(&self, name: &str) -> Option<RelationId> {
        self.id_by_name.get(name).copied()
    }

    /// The name of a relation number.
    pub fn name_of(&self, relation_id: RelationId) -> Option<&str> {
        self.name_by_id
            .get(usize::from(relation_id))
            .map(AsRef::as_ref)
    }

    pub const fn len(&self) -> usize {
        self.name_by_id.len()
    }

    pub const fn is_empty(&self) -> bool {
        self.name_by_id.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_names_get_numbers_in_order() {
        let mut table = RelationTable::default();
        assert_eq!(table.id_or_insert("ACTED_IN"), Ok(0));
        assert_eq!(table.id_or_insert("SUPPLIED_BY"), Ok(1));
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn same_name_keeps_its_number() {
        let mut table = RelationTable::default();
        assert_eq!(table.id_or_insert("ACTED_IN"), Ok(0));
        assert_eq!(table.id_or_insert("SUPPLIED_BY"), Ok(1));
        assert_eq!(table.id_or_insert("ACTED_IN"), Ok(0));
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn number_and_name_round_trip() {
        let mut table = RelationTable::default();
        assert_eq!(table.id_or_insert("REFERENCES"), Ok(0));
        assert_eq!(table.name_of(0), Some("REFERENCES"));
        assert_eq!(table.id_of("REFERENCES"), Some(0));
    }

    #[test]
    fn unknown_name_and_number_give_nothing() {
        let table = RelationTable::default();
        assert_eq!(table.id_of("ACTED_IN"), None);
        assert_eq!(table.name_of(7), None);
    }

    #[test]
    fn empty_name_is_rejected() {
        let mut table = RelationTable::default();
        assert_eq!(table.id_or_insert(""), Err(GraphError::EmptyRelationType));
        assert!(table.is_empty());
    }

    #[test]
    fn stops_when_numbers_run_out() {
        let mut table = RelationTable::default();
        for number in 0..RelationTable::MAXIMUM_RELATIONS {
            assert!(table.id_or_insert(&format!("TYPE_{number}")).is_ok());
        }
        assert_eq!(
            table.id_or_insert("ONE_TOO_MANY"),
            Err(GraphError::TooManyRelationTypes {
                maximum: RelationTable::MAXIMUM_RELATIONS
            })
        );
        // a known name still works when the table is full
        assert_eq!(table.id_or_insert("TYPE_0"), Ok(0));
    }
}
