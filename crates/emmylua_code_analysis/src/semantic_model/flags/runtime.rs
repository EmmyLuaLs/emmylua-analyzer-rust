//! Resolve the table behind a flag enum at a read or completion site.
use super::FlagEnum;
use crate::semantic_model::prelude::*;
use emmylua_parser::{LuaLoopStat, LuaTableExpr};

/// Only queried for an annotated flag table. Resolve aliases with the same
/// access paths used by normal field reads, leaving uncertain receivers open.
pub(crate) type FlagWrites = HashMap<LuaMemberKey, Vec<FlagWrite>>;

pub(crate) struct FlagWrite {
    receiver: Option<AccessPath>,
    member: SemanticId,
}

/// Trace from the latest write, but use the initializer for paths that
/// skip that write (for example, when an `if` condition is false).
pub(crate) struct FlagField {
    pub ty: LuaType,
    pub member: SemanticId,
    pub write: Option<SemanticId>,
}

enum FlagValue {
    Original,
    Assigned(SemanticId),
    Uncertain,
}

impl FlagEnum {
    /// Only emit a symbolic value if the same table is visible and neither
    /// it nor one of its flag fields has been overwritten at the use site.
    pub fn runtime_name_at(&self, model: &SemanticModel, position: TextSize) -> Option<&str> {
        let name = self.runtime_name.as_deref()?;
        let start = if model.file_id() == self.defined_in {
            self.defined_at
        } else {
            if !self.unchanged_at_export(model) {
                return None;
            }
            TextSize::default()
        };
        let facts = model.file_facts()?;
        let mut path = name.split('.');
        let root = path.next()?;
        let decl = facts.find_visible_decl_before_offset(root, position);
        let local = decl
            .filter(|decl| decl.kind.is_local())
            .map(|decl| &decl.id);
        if start > position
            || self.runtime_local.as_ref() != local
            // A global defined in a private or reassigned environment is
            // not necessarily reachable from the use site.
            || (local.is_none() && [start, position].into_iter().any(|at| {
                facts.find_visible_decl_before_offset("_ENV", at).is_some()
            }))
        {
            return None;
        }
        if let Some(decl) = decl
            && (decl.name_offset() >= start || model.flag_binding_changed(decl, start, position))
        {
            return None;
        }
        let mut receiver = AccessPath {
            root: local
                .cloned()
                .unwrap_or_else(|| SemanticId::name(root.into())),
            keys: Vec::new(),
        };
        let written = |owner: &AccessPath, key: &LuaMemberKey| {
            !matches!(
                model.flag_write(owner, key, start, position),
                FlagValue::Original
            )
        };
        for segment in path {
            let key = LuaMemberKey::from(segment);
            if written(&receiver, &key) {
                return None;
            }
            receiver.keys.push(key);
        }
        (!self
            .members
            .iter()
            .any(|flag| written(&receiver, &flag.key)))
        .then_some(name)
    }

    /// A global symbol or an imported table can already have changed
    /// before the importing file first reads it.
    fn unchanged_at_export(&self, model: &SemanticModel) -> bool {
        *self.stable_at_export.get_or_init(|| {
            let origin = model.model_for(self.defined_in);
            origin.chunk().is_some_and(|chunk| {
                self.runtime_name_at(&origin, chunk.get_range().end())
                    .is_some()
            })
        })
    }
}

impl SemanticModel<'_> {
    /// Only the runtime table owns fields. A named mask, including an alias,
    /// represents an integer and cannot be used as the receiver.
    pub(crate) fn flag_field(&self, index: &LuaIndexExpr, at: TextSize) -> Option<FlagField> {
        let prefix = index.get_prefix_expr()?;
        let LuaType::TableConst(table) = self.type_of_expr_at(prefix.get_syntax_id(), at) else {
            return None;
        };
        let def = self.table_enum_def(table.file_id, table.value)?;
        let ty = self.type_def_ref(def);
        let flags = self.flag_enum(&ty)?;
        let usage = self.member_use(index.get_syntax_id())?;

        let key = if let Some(expr) = usage.key_expr {
            type_eval::member_key_from_literal(&self.type_of_expr_at(expr, at))?
        } else {
            usage.key.clone()
        };
        let field = flags.members.iter().find(|field| field.key == key)?;
        let result = |ty, write| {
            Some(FlagField {
                ty,
                member: field.id.clone(),
                write,
            })
        };
        if usage.is_write {
            return result(ty, None);
        }
        let initial = || LuaType::FlagConst(flags.id.clone(), field.value);
        let owner = flow::stable_access_path(self, &prefix)
            .map(|(root, keys)| AccessPath { root, keys })
            .or_else(|| usage.receiver.clone());
        let Some(owner) = owner else {
            return result(initial(), None);
        };
        let start = if table.file_id == self.file_id() {
            flags.defined_at
        } else {
            TextSize::default()
        };
        if let Some(decl) = self.file_facts()?.decl_by_id(&owner.root)
            && self.flag_binding_changed(decl, start, at)
        {
            return result(LuaType::Unknown, None);
        }
        match self.flag_write(&owner, &key, start, at) {
            FlagValue::Original => result(initial(), None),
            FlagValue::Assigned(member) => result(ty, Some(member)),
            FlagValue::Uncertain => result(ty, None),
        }
    }

    pub(super) fn flag_binding_changed(&self, decl: &Decl, start: TextSize, at: TextSize) -> bool {
        let Some(tree) = self.flow_tree() else {
            return false;
        };
        tree.decl_assignment_flows(&decl.id).any(|id| {
            let Some(write) = tree
                .get_flow_node(id)
                .and_then(|node| node.kind.assignment_syntax())
            else {
                return false;
            };
            let range = write.get_range();
            range.start() >= start
                && !range.contains(at)
                && (range.end() <= at || self.write_order_uncertain(at, range.start()))
        })
    }

    /// A later write can run first in another closure or an earlier loop iteration.
    fn write_order_uncertain(&self, at: TextSize, write: TextSize) -> bool {
        self.enclosing_closure_at(at) != self.enclosing_closure_at(write)
            || (write > at
                && self.chunk().is_some_and(|chunk| {
                    let node = chunk.syntax().covering_element(rowan::TextRange::empty(at));
                    node.ancestors()
                        .filter_map(LuaLoopStat::cast)
                        .any(|loop_stat| loop_stat.get_range().contains(write))
                }))
    }

    fn flag_writes(&self) -> Option<Rc<FlagWrites>> {
        if let Some(writes) = self.cache.borrow().flag_writes.get(&self.file_id()) {
            return Some(writes.clone());
        }
        let facts = self.file_facts()?;
        let tree = self.syntax_tree()?;
        let mut writes = FlagWrites::new();
        for usage in facts.member_uses.iter().filter(|usage| usage.is_write) {
            let receiver = usage
                .syntax
                .to_node(&tree)
                .and_then(LuaIndexExpr::cast)
                .and_then(|index| index.get_prefix_expr())
                .and_then(|prefix| flow::stable_access_path(self, &prefix))
                .map(|(root, keys)| AccessPath { root, keys })
                .or_else(|| usage.receiver.clone());
            writes
                .entry(usage.key.clone())
                .or_default()
                .push(FlagWrite {
                    receiver,
                    member: SemanticId::member(self.file_id(), usage.key_range),
                });
        }
        let writes = Rc::new(writes);
        self.cache
            .borrow_mut()
            .flag_writes
            .insert(self.file_id(), writes.clone());
        Some(writes)
    }

    fn flag_write(
        &self,
        owner: &AccessPath,
        key: &LuaMemberKey,
        start: TextSize,
        at: TextSize,
    ) -> FlagValue {
        let Some(writes) = self.flag_writes() else {
            return FlagValue::Original;
        };
        let mut latest = FlagValue::Original;
        for candidate in [key, &LuaMemberKey::None] {
            for write in writes.get(candidate).into_iter().flatten() {
                let Some(range) = write.member.member_key_range() else {
                    continue;
                };
                let pos = range.start();
                if pos < start || pos == at {
                    continue;
                }
                let exact = write.receiver.as_ref() == Some(owner);
                if !exact && let Some(receiver) = &write.receiver {
                    // Writes to a separate, stable table cannot overwrite a flag.
                    if let Some(decl) = self.file_facts().and_then(|f| f.decl_by_id(&receiver.root))
                        && decl.kind.is_local()
                        && (receiver.keys.is_empty() || decl.name.as_str() == "_G")
                        && decl.value_expr_syntax.is_some_and(|id| {
                            self.syntax_tree()
                                .and_then(|tree| id.to_node(&tree))
                                .and_then(LuaTableExpr::cast)
                                .is_some()
                        })
                        && !self.flag_binding_changed(decl, decl.name_offset(), pos)
                    {
                        continue;
                    }
                }
                if self.write_order_uncertain(at, pos) {
                    return FlagValue::Uncertain;
                }
                if pos < at {
                    if !exact || candidate.is_none() {
                        return FlagValue::Uncertain;
                    }
                    latest = FlagValue::Assigned(write.member.clone());
                }
            }
        }
        latest
    }
}
