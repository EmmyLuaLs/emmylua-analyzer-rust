use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct Doc {
    pub name: String,
    pub display: Option<String>,
    pub supers: Option<String>,
    pub namespace: Option<String>,
    pub fields: Option<Vec<MemberDoc>>,
    pub methods: Option<Vec<MemberDoc>>,
    pub property: Property,
    /// Parameters of a simple global function, with their rendered types and descriptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<MemberParam>,
    /// Return values of a simple global function, with their rendered types and descriptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub returns: Vec<MemberParam>,
    /// Correlated alternative return tuples from `---@return_overload`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub return_overloads: Vec<Vec<MemberParam>>,
    /// Thrown-error types of a simple global function, with their rendered types and descriptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raises: Vec<MemberParam>,
    /// Additional signatures from `---@overload` declarations (rendered code blocks).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overloads: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct MemberDoc {
    pub name: String,
    /// Stable in-page anchor id used by intra-doc links.
    #[serde(default)]
    pub anchor: String,
    pub display: String,
    pub property: Property,
    /// Parameters of a function member, with their rendered types and descriptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<MemberParam>,
    /// Return values of a function member, with their rendered types and descriptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub returns: Vec<MemberParam>,
    /// Correlated alternative return tuples from `---@return_overload`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub return_overloads: Vec<Vec<MemberParam>>,
    /// Thrown-error types of a function member, with their rendered types and descriptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raises: Vec<MemberParam>,
    /// Additional signatures from `---@overload` declarations (rendered code blocks).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overloads: Vec<String>,
}

/// A documented parameter or return value of a function member.
#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct MemberParam {
    pub name: String,
    /// Rendered type, when it is known.
    pub type_text: Option<String>,
    /// `@param` / `@return` description, when it is present.
    pub description: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct Property {
    pub description: Option<String>,
    pub see: Option<String>,
    pub deprecated: Option<String>,
    pub other: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct MkdocsIndex {
    pub site_name: String,
    pub types: Vec<IndexStruct>,
    pub modules: Vec<IndexStruct>,
    pub globals: Vec<IndexStruct>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IndexStruct {
    pub name: String,
    pub file: String,
}
