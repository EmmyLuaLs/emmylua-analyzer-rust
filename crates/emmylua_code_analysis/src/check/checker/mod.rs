//! Checker collection: `Checker` trait + `CheckContext` (collect + filter) + `check_file` (registry).
//! Mirrors `diagnostic::checker`; each check covers one file.

pub mod access_invisible;
pub mod analyze_error;
pub mod assign_type_mismatch;
pub mod attribute_check;
pub mod await_in_sync;
pub mod call_non_callable;
pub mod cast_type_mismatch;
pub mod check_export;
pub mod check_field;
pub mod check_return_count;
pub mod circle_doc_class;
pub mod code_style;
pub mod deprecated;
pub mod discard_returns;
pub mod duplicate_field;
pub mod duplicate_index;
pub mod duplicate_require;
pub mod duplicate_type;
pub mod enum_value_mismatch;
pub mod format_string;
pub mod generic_constraint_mismatch;
pub mod global_non_module;
pub mod incomplete_signature_doc;
pub mod local_const_reassign;
pub mod need_check_nil;
pub mod param_count;
pub mod param_type_check;
pub mod readonly;
pub mod redefined_local;
pub mod require_module_visibility;
pub mod return_type_mismatch;
pub mod syntax_error;
pub mod type_access_modifier;
pub mod unbalanced_assignments;
pub mod undefined_doc_param;
pub mod undefined_field;
pub mod undefined_global;
pub mod unknown_doc_tag;
pub mod unnecessary_assert;
pub mod unnecessary_if;
pub mod unresolved_require;
pub mod unused;

use std::sync::Arc;

use lsp_types::{DiagnosticSeverity, DiagnosticTag};
use rowan::TextRange;

use crate::semantic_model::SemanticModel;
use crate::{DiagnosticCode, LuaType, LuaTypeDeclId};

use super::config::CheckConfig;

/// Whether `name` is a generic parameter declared in the current file.
pub(super) fn is_generic_param_name(semantic_model: &SemanticModel<'_>, name: &str) -> bool {
    semantic_model.file_facts().is_some_and(|facts| {
        facts.is_unconstrained_generic_name(name)
            || facts.generic_param_constraints(name).next().is_some()
    })
}

fn named_type_union_matches(
    ty: &LuaType,
    predicate: &mut dyn FnMut(&LuaTypeDeclId) -> bool,
) -> bool {
    match ty {
        LuaType::Ref(id) | LuaType::Def(id) => predicate(id),
        LuaType::Union(union) => {
            let mut has_named = false;
            for member in union.iter() {
                if matches!(member, LuaType::Nil) {
                    continue;
                }
                if !named_type_union_matches(member, predicate) {
                    return false;
                }
                has_named = true;
            }
            has_named
        }
        LuaType::MultiLineUnion(union) => {
            let mut has_named = false;
            for member in union.iter() {
                if matches!(member, LuaType::Nil) {
                    continue;
                }
                if !named_type_union_matches(member, predicate) {
                    return false;
                }
                has_named = true;
            }
            has_named
        }
        _ => false,
    }
}

/// Named type reference without a `TypeDef`, excluding generic parameters.
/// Handles optional (`Missing?`) and multi-line unions, treating `Nil` as neutral.
pub(super) fn is_unresolved_named_type(semantic_model: &SemanticModel<'_>, ty: &LuaType) -> bool {
    named_type_union_matches(ty, &mut |id| {
        semantic_model.type_def_of(id).is_none()
            && !is_generic_param_name(semantic_model, id.get_name())
    })
}

/// Generic-parameter reference without a `TypeDef` (optionally `T?`).
pub(super) fn is_generic_param_ref(semantic_model: &SemanticModel<'_>, ty: &LuaType) -> bool {
    named_type_union_matches(ty, &mut |id| {
        semantic_model.type_def_of(id).is_none()
            && is_generic_param_name(semantic_model, id.get_name())
    })
}

/// A diagnostic result entry (decoupled from LSP via TextRange; consumers convert to LSP).
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub range: TextRange,
    pub code: DiagnosticCode,
    pub message: String,
    pub severity: DiagnosticSeverity,
    pub tags: Option<Vec<DiagnosticTag>>,
    /// Extra data (consumed by code actions; e.g. tag name for unknown_doc_tag).
    pub data: Option<serde_json::Value>,
}

/// A validation error before diagnostic settings are applied.
pub(super) struct Mismatch {
    pub code: DiagnosticCode,
    pub range: TextRange,
    pub message: String,
}

/// Checker trait (mirrors `diagnostic::checker::Checker`).
pub trait Checker {
    /// Diagnostic codes handled by this check (used to skip the whole check by config).
    const CODES: &[DiagnosticCode];

    fn check(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>);
}

/// If all codes for this check are disabled in config, skip the whole check.
/// A file-level `---@diagnostic enable: code` can force it on (mirrors legacy `is_checker_enable_by_code`).
fn run_check<T: Checker>(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>) {
    let file_enabled = semantic_model
        .file_facts()
        .map(|facts| &facts.file_diagnostic_enabled);
    if T::CODES.iter().any(|code| {
        context.config.is_code_enabled(code)
            || file_enabled.is_some_and(|enabled| enabled.contains(code))
    }) {
        T::check(context, semantic_model);
    }
}

/// Check context: collects candidate diagnostics, then filters through `CheckConfig` before enqueueing.
pub struct CheckContext<'a> {
    pub semantic_model: &'a SemanticModel<'a>,
    pub(crate) config: Arc<CheckConfig>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> CheckContext<'a> {
    pub fn new(semantic_model: &'a SemanticModel<'a>, config: Arc<CheckConfig>) -> Self {
        Self {
            semantic_model,
            config,
            diagnostics: Vec::new(),
        }
    }

    /// Collects a diagnostic (filtered first: disabled codes are dropped; severity/tags determined by config).
    ///
    /// Filter order mirrors legacy `DiagnosticContext::add_diagnostic`:
    /// file-level force-enable -> global config -> file-level disable -> per-line `---@diagnostic disable*`.
    pub fn add_diagnostic<T: AsRef<str>>(
        &mut self,
        code: DiagnosticCode,
        range: TextRange,
        message: T,
    ) {
        self.add_diagnostic_with_data(code, range, message.as_ref().into(), None);
    }

    /// Collects a diagnostic with extra data (consumed by code actions etc.).
    pub fn add_diagnostic_with_data(
        &mut self,
        code: DiagnosticCode,
        range: TextRange,
        message: String,
        data: Option<serde_json::Value>,
    ) {
        if !self.is_diagnostic_enabled(code, range) {
            return;
        }
        let severity = self.config.severity_of(&code);
        let tags = default_tags(&code);
        self.diagnostics.push(Diagnostic {
            range,
            code,
            message,
            severity,
            tags,
            data,
        });
    }

    pub(super) fn is_diagnostic_enabled(&self, code: DiagnosticCode, range: TextRange) -> bool {
        if let Some(facts) = self.semantic_model.file_facts() {
            let force_enable = facts.file_diagnostic_enabled.contains(&code);
            if !force_enable {
                if !self.config.is_code_enabled(&code) {
                    return false;
                }
                if facts.file_diagnostic_disabled.contains(&code) {
                    return false;
                }
            }
            if facts.is_range_diagnostic_disabled(&code, &range) {
                return false;
            }
        } else if !self.config.is_code_enabled(&code) {
            return false;
        }
        true
    }

    /// Whether the name is in the `emmyrc.diagnostics.globals` / `globals_regex` allowlist.
    pub fn is_global_disabled(&self, name: &str) -> bool {
        self.config.is_global_disabled(name)
    }

    pub fn into_diagnostics(self) -> Vec<Diagnostic> {
        self.diagnostics
    }
}

/// Runs all registered checks on a single file (filtered by config).
#[allow(dead_code)]
fn run_checked<T: Checker>(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>) {
    let start = std::time::Instant::now();
    run_check::<T>(context, semantic_model);
    let elapsed = start.elapsed();

    if let Some(profile) = context.config.profile() {
        profile.record(std::any::type_name::<T>(), elapsed);
    }
}

/// Definition-only files never produce diagnostics.
///
/// - `---@meta` files are definitions for other files to consume;
/// - library/std/non-main workspace files are the same: they provide API surface
///   but are not edited as part of the user's project, so diagnostics are suppressed.
fn should_skip_diagnostics(semantic_model: &SemanticModel<'_>) -> bool {
    if semantic_model
        .file_facts()
        .is_some_and(|facts| facts.is_meta)
    {
        return true;
    }
    semantic_model
        .workspace_id_of(semantic_model.file_id())
        .is_none_or(|ws_id| !ws_id.is_main())
}

pub fn check_file(semantic_model: &SemanticModel<'_>, config: Arc<CheckConfig>) -> Vec<Diagnostic> {
    if should_skip_diagnostics(semantic_model) {
        return Vec::new();
    }
    let mut context = CheckContext::new(semantic_model, config);
    run_checked::<syntax_error::SyntaxErrorChecker>(&mut context, semantic_model);
    run_checked::<analyze_error::AnalyzeErrorChecker>(&mut context, semantic_model);
    run_checked::<unused::UnusedChecker>(&mut context, semantic_model);
    run_checked::<deprecated::DeprecatedChecker>(&mut context, semantic_model);
    run_checked::<undefined_global::UndefinedGlobal>(&mut context, semantic_model);
    run_checked::<undefined_doc_param::UndefinedDocParamChecker>(&mut context, semantic_model);
    run_checked::<unbalanced_assignments::UnbalancedAssignmentsChecker>(
        &mut context,
        semantic_model,
    );
    run_checked::<redefined_local::RedefinedLocalChecker>(&mut context, semantic_model);
    run_checked::<duplicate_require::DuplicateRequireChecker>(&mut context, semantic_model);
    run_checked::<duplicate_type::DuplicateTypeChecker>(&mut context, semantic_model);
    run_checked::<type_access_modifier::InconsistentTypeAccessModifierChecker>(
        &mut context,
        semantic_model,
    );
    run_checked::<circle_doc_class::CircleDocClassChecker>(&mut context, semantic_model);
    run_checked::<unknown_doc_tag::UnknownDocTagChecker>(&mut context, semantic_model);
    run_checked::<local_const_reassign::LocalConstReassignChecker>(&mut context, semantic_model);
    run_checked::<param_type_check::ParamTypeChecker>(&mut context, semantic_model);
    run_checked::<return_type_mismatch::ReturnTypeMismatchChecker>(&mut context, semantic_model);
    run_checked::<assign_type_mismatch::AssignTypeMismatchChecker>(&mut context, semantic_model);
    run_checked::<code_style::invert_if::InvertIfChecker>(&mut context, semantic_model);
    run_checked::<
        code_style::non_literal_expressions_in_assert::NonLiteralExpressionsInAssertChecker,
    >(&mut context, semantic_model);
    run_checked::<code_style::preferred_local_alias::PreferredLocalAliasChecker>(
        &mut context,
        semantic_model,
    );
    run_checked::<generic_constraint_mismatch::GenericConstraintMismatchChecker>(
        &mut context,
        semantic_model,
    );
    run_checked::<param_count::ParamCountChecker>(&mut context, semantic_model);
    run_checked::<check_return_count::CheckReturnCountChecker>(&mut context, semantic_model);
    run_checked::<incomplete_signature_doc::IncompleteSignatureDocChecker>(
        &mut context,
        semantic_model,
    );
    run_checked::<unnecessary_assert::UnnecessaryAssertChecker>(&mut context, semantic_model);
    run_checked::<unnecessary_if::UnnecessaryIfChecker>(&mut context, semantic_model);
    run_checked::<await_in_sync::AwaitInSyncChecker>(&mut context, semantic_model);
    run_checked::<access_invisible::AccessInvisibleChecker>(&mut context, semantic_model);
    run_checked::<cast_type_mismatch::CastTypeMismatchChecker>(&mut context, semantic_model);
    run_checked::<call_non_callable::CallNonCallableChecker>(&mut context, semantic_model);
    run_checked::<enum_value_mismatch::EnumValueMismatchChecker>(&mut context, semantic_model);
    run_checked::<format_string::FormatStringChecker>(&mut context, semantic_model);
    run_checked::<attribute_check::AttributeCheckChecker>(&mut context, semantic_model);
    run_checked::<need_check_nil::NeedCheckNilChecker>(&mut context, semantic_model);
    run_checked::<unresolved_require::UnresolvedRequireChecker>(&mut context, semantic_model);
    run_checked::<require_module_visibility::RequireModuleVisibilityChecker>(
        &mut context,
        semantic_model,
    );
    run_checked::<undefined_field::UndefinedFieldChecker>(&mut context, semantic_model);
    run_checked::<check_export::CheckExportChecker>(&mut context, semantic_model);
    run_checked::<duplicate_field::DuplicateFieldChecker>(&mut context, semantic_model);
    run_checked::<duplicate_index::DuplicateIndexChecker>(&mut context, semantic_model);
    run_checked::<readonly::ReadOnlyChecker>(&mut context, semantic_model);
    run_checked::<check_field::CheckFieldChecker>(&mut context, semantic_model);
    run_checked::<discard_returns::DiscardReturnsChecker>(&mut context, semantic_model);
    run_checked::<global_non_module::GlobalInNonModuleChecker>(&mut context, semantic_model);
    let mut ranges: Vec<_> = semantic_model
        .type_evaluation_errors()
        .into_iter()
        .map(|origin| {
            origin
                .and_then(|id| semantic_model.type_def_of(&id))
                .filter(|def| def.file_id == semantic_model.file_id())
                .map_or(TextRange::empty(0.into()), |def| def.name_range)
        })
        .collect();
    ranges.sort_unstable_by_key(|range| (range.start(), range.end()));
    ranges.dedup();
    for range in ranges {
        context.add_diagnostic(
            DiagnosticCode::TypeComplexity,
            range,
            t!("Type evaluation is too complex or possibly infinite."),
        );
    }
    context.into_diagnostics()
}

fn default_tags(code: &DiagnosticCode) -> Option<Vec<DiagnosticTag>> {
    match code {
        DiagnosticCode::Unused | DiagnosticCode::UnreachableCode => {
            Some(vec![DiagnosticTag::UNNECESSARY])
        }
        DiagnosticCode::Deprecated => Some(vec![DiagnosticTag::DEPRECATED]),
        _ => None,
    }
}
