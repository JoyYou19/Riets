use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GraphError {
    #[error("document '{0}' cannot be linked to itself")]
    SelfLink(String),
    #[error("too many relation types: the maximum is {maximum}")]
    TooManyRelationTypes { maximum: usize },
    #[error("too many edges in one list: the maximum is {maximum}")]
    TooManyEdges { maximum: usize },
    #[error("relation type must not be empty")]
    EmptyRelationType,
    #[error("document id must not be empty")]
    EmptyDocumentId,
    #[error("graph record is damaged: {0}")]
    DamagedRecord(String),
    #[error("graph snapshot is damaged:{0}")]
    DamagedSnapshot(String),
   
}
