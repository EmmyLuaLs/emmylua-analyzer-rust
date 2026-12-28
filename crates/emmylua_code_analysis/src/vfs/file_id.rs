use std::cmp;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Eq, PartialEq, Hash, Debug, Clone, Copy)]
#[non_exhaustive]
pub struct FileId {
    pub id: u32,
}

/// Why a raw `u32` cannot be used as a [`FileId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidFileIdReason {
    /// `u32::MAX` is reserved for the virtual/removed slot marker.
    Virtual,
    /// Above the documented [`FileId::MAX_ID`] hard limit.
    OutOfRange,
    /// Not a live file id in the target database.
    NotInDatabase,
}

/// Validation error returned when constructing or addressing a [`FileId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidFileId {
    pub id: u32,
    pub reason: InvalidFileIdReason,
}

impl InvalidFileId {
    pub fn new(id: u32, reason: InvalidFileIdReason) -> Self {
        Self { id, reason }
    }
}

impl fmt::Display for InvalidFileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.reason {
            InvalidFileIdReason::Virtual => write!(f, "file id {} is the virtual marker", self.id),
            InvalidFileIdReason::OutOfRange => {
                write!(f, "file id {} is outside the valid id space", self.id)
            }
            InvalidFileIdReason::NotInDatabase => {
                write!(f, "file id {} does not belong to this database", self.id)
            }
        }
    }
}

impl std::error::Error for InvalidFileId {}

impl Serialize for FileId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u32(self.id)
    }
}

impl<'de> Deserialize<'de> for FileId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let id = u32::deserialize(deserializer)?;
        FileId::try_new(id).map_err(serde::de::Error::custom)
    }
}

impl FileId {
    /// Hard upper bound for user-visible file ids.
    ///
    /// Kept well below `u32::MAX` so a corrupted/adversarial raw id cannot
    /// collide with [`FileId::VIRTUAL`] or be mistaken for a valid allocator
    /// result. Normal databases allocate ids sequentially from zero.
    pub const MAX_ID: u32 = (1 << 30) - 1;

    /// Creates a file id from a raw numeric value without validation.
    ///
    /// Database mutation APIs validate the id before using it. For untrusted
    /// values, such as deserialized payloads, use [`FileId::try_new`] instead.
    pub fn new(id: u32) -> Self {
        FileId { id }
    }

    /// Validates and constructs a file id.
    ///
    /// The virtual marker and ids above [`FileId::MAX_ID`] are rejected. A
    /// syntactically valid id still has to belong to the target database when
    /// passed to a database write API.
    pub fn try_new(id: u32) -> Result<Self, InvalidFileId> {
        if id == FileId::VIRTUAL.id {
            Err(InvalidFileId::new(id, InvalidFileIdReason::Virtual))
        } else if id > FileId::MAX_ID {
            Err(InvalidFileId::new(id, InvalidFileIdReason::OutOfRange))
        } else {
            Ok(FileId { id })
        }
    }

    pub const VIRTUAL: FileId = FileId { id: u32::MAX };
}

impl PartialOrd for FileId {
    fn partial_cmp(&self, other: &Self) -> Option<cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FileId {
    fn cmp(&self, other: &Self) -> cmp::Ordering {
        self.id.cmp(&other.id)
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct InFiled<N> {
    pub file_id: FileId,
    pub value: N,
}

impl<N> InFiled<N> {
    pub fn new(file_id: FileId, value: N) -> Self {
        InFiled { file_id, value }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json;

    #[test]
    fn test_file_id_serialization() {
        let file_id = FileId { id: 42 };
        let serialized = serde_json::to_string(&file_id).unwrap();
        // u32 is serialized as a number, so the JSON representation is "42"
        assert_eq!(serialized, "42");
        let deserialized: FileId = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized, file_id);
    }

    #[test]
    fn test_file_id_new_and_virtual() {
        let new_file_id = FileId::new(0);
        assert_eq!(new_file_id.id, 0);

        let virtual_id = FileId::VIRTUAL;
        assert_eq!(virtual_id.id, u32::MAX);
        assert_eq!(FileId::new(u32::MAX), virtual_id);

        assert_eq!(
            FileId::try_new(u32::MAX)
                .expect_err("virtual id must be rejected")
                .reason,
            InvalidFileIdReason::Virtual
        );
        assert_eq!(
            FileId::try_new(FileId::MAX_ID + 1)
                .expect_err("out of range id must be rejected")
                .reason,
            InvalidFileIdReason::OutOfRange
        );
        assert_eq!(
            FileId::try_new(FileId::MAX_ID).expect("max id is valid").id,
            FileId::MAX_ID
        );
    }

    #[test]
    fn test_file_id_deserialization_rejects_invalid_ids() {
        for invalid in [FileId::MAX_ID + 1, u32::MAX] {
            let error = serde_json::from_str::<FileId>(&invalid.to_string())
                .expect_err("invalid file id must be rejected during deserialization");
            assert!(error.to_string().contains("file id"), "{error}");
        }
    }

    #[test]
    fn test_infiled_new() {
        let file_id = FileId { id: 10 };
        let infiled = InFiled::new(file_id, "test_value");
        assert_eq!(infiled.file_id, file_id);
        assert_eq!(infiled.value, "test_value");
    }

    #[test]
    fn test_file_id_deserialization_error() {
        // Provide an invalid JSON value for FileId to trigger an error.
        let json_invalid = "[42]";
        let result: Result<FileId, _> = serde_json::from_str(json_invalid);
        assert!(result.is_err());
    }
}
