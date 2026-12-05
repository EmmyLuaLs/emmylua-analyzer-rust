//! Field types after an assignment to their receiver.

use std::collections::{HashMap, HashSet};

use emmylua_parser::{
    BinaryOperator, LuaAstNode, LuaExpr, LuaFuncStat, LuaIndexExpr, LuaNameExpr, LuaSyntaxId,
    LuaSyntaxKind, LuaSyntaxNode, LuaTableExpr, LuaVarExpr,
};
use rowan::{TextRange, TextSize};

use crate::semantic_db::def::{AccessPath, DeclKind, MemberSource, SemanticId};
use crate::semantic_db::facts::FileFacts;
use crate::semantic_db::flow::{
    FlowAntecedent, FlowEffect, FlowId, FlowNodeKind, FlowTree, LuaClosureId,
};
use crate::{LuaMemberKey, LuaType};

use super::super::{member, type_eval};
use super::{
    MemberTrace, SemanticModel, assignment_antecedent_reachable, assignment_target_index,
    branch_path_reachable, cache, field_rhs_flow_type, flow_assign_stat,
    is_unasserted_self_assignment, literal_type, member_assignment_value, narrow_index_condition,
    normalize_condition, unparenthesized,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FieldPresence {
    Present,
    MaybeAbsent,
    Unknown,
}

impl FieldPresence {
    fn from_type(ty: &LuaType) -> Self {
        if ty.is_nullable() {
            Self::MaybeAbsent
        } else if ty.is_optional() || ty.is_never() {
            Self::Unknown
        } else {
            Self::Present
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq, Hash)]
struct FieldPath {
    presence: Option<FieldPresence>,
    /// Truthiness facts for the current values. Assignments end those facts.
    guards: Vec<(TextSize, bool)>,
}

/// Flow information shared by field checks at one reference to an inferred local table.
pub(crate) struct LocalTableFlow<'db> {
    root: LuaSyntaxNode,
    facts: &'db FileFacts,
    tree: &'db FlowTree,
    decl: &'db SemanticId,
    initializer: FlowId,
    reference: FlowId,
    escapes: HashSet<FlowId>,
}

impl<'db> LocalTableFlow<'db> {
    pub(crate) fn new(
        model: &SemanticModel<'db>,
        table: &LuaTableExpr,
        range: TextRange,
    ) -> Option<Self> {
        let root = table.get_root();
        let expr = LuaExpr::cast(LuaSyntaxId::to_node_at_range(&root, range)?)?;
        let LuaExpr::NameExpr(name) = unparenthesized(expr)? else {
            return None;
        };
        let closure = LuaClosureId::from_node(table.syntax());
        let facts = model.file_facts()?;
        let decl = facts.decl_by_id(&model.resolve_local_name(name.get_position())?)?;
        let owner = decl.owner_syntax?;
        if !matches!(decl.kind, DeclKind::Local { is_iter: false, .. })
            || decl.doc_type_syntax.is_some()
            || facts.type_def_by_owner_syntax(owner).is_some()
            || LuaClosureId::from_node(name.syntax()) != closure
            || decl.multi_return_index.unwrap_or(0) != 0
            || decl.value_expr_syntax?.get_range()
                != outer_parens(table.syntax().clone()).text_range()
        {
            return None;
        }

        let tree = model.flow_tree()?;
        let reference = tree.get_flow_id(name.get_syntax_id())?;
        if tree.is_loop_reachable(reference) {
            return None;
        }
        let mut escapes = HashSet::new();
        for syntax in facts.references_to(decl) {
            let node = syntax.to_node_from_root(&root)?;
            if LuaClosureId::from_node(&node) != closure {
                return None;
            }
            if syntax.get_range().start() < name.get_position()
                && !known_field_reference(facts, node, syntax)
            {
                escapes.insert(tree.get_flow_id(syntax)?);
            }
        }
        Some(Self {
            root,
            facts,
            tree,
            decl: &decl.id,
            initializer: tree.decl_position_flow(owner.get_range().start())?,
            reference,
            escapes,
        })
    }

    /// Refine the inferred field contract's nilability at this reference.
    pub(crate) fn refine_field_type(
        &self,
        model: &SemanticModel,
        field: &LuaMemberKey,
        contract: LuaType,
        constructor_supplies_value: bool,
    ) -> LuaType {
        let initial = if constructor_supplies_value {
            FieldPresence::from_type(&contract)
        } else {
            FieldPresence::MaybeAbsent
        };
        match self.field_presence(model, field, initial) {
            FieldPresence::MaybeAbsent => LuaType::optional(contract),
            FieldPresence::Present if contract.is_nullable() && !contract.is_nil() => {
                let present = contract.filter_components(|ty| !ty.is_nil());
                if present.is_never() {
                    contract
                } else {
                    present
                }
            }
            _ => contract,
        }
    }

    fn field_presence(
        &self,
        model: &SemanticModel,
        field: &LuaMemberKey,
        initial: FieldPresence,
    ) -> FieldPresence {
        // A literal-key access: no dynamic keys.
        let target: super::IndexTarget = ((self.decl.clone(), vec![field.clone()]), Vec::new());
        let mut result = None;
        let mut visited = 0;
        let mut local_guard_writes = HashMap::new();
        let stopped = branch_path_reachable(
            model,
            self.tree,
            Some(&FlowAntecedent::Single(self.reference)),
            FieldPath::default(),
            |node, condition, path| {
                // Distinct guard combinations can revisit a node. Bound the work
                // by the size of the CFG and keep the original contract on exhaustion.
                visited += 1;
                if visited > self.tree.node_count() as usize * 2 {
                    return Some(true);
                }
                if self.escapes.contains(&node.id) {
                    path.presence = Some(FieldPresence::Unknown);
                }
                if !path.guards.is_empty() {
                    for effect in self.tree.get_flow_effects(node.id) {
                        if let FlowEffect::AssignDecl {
                            decl: SemanticId::Decl(decl),
                            ..
                        } = effect
                        {
                            path.guards
                                .retain(|(offset, _)| *offset != decl.name_range.start());
                        }
                    }
                }
                if let Some((cond, truthy)) = condition {
                    if !self.accept_guard(
                        model,
                        &mut local_guard_writes,
                        path,
                        cond.clone(),
                        truthy,
                    ) {
                        return Some(false);
                    }
                    if path.presence.is_none()
                        && narrow_index_condition(model, &target, None, cond, truthy).is_some()
                    {
                        path.presence = Some(FieldPresence::Present);
                    }
                }
                if node.id == self.initializer {
                    path.presence.get_or_insert(initial);
                    if self.tree.has_condition() {
                        return None;
                    }
                    // No earlier guards can affect this path.
                    if !assignment_antecedent_reachable(model, self.tree, node.id) {
                        return Some(false);
                    }
                } else if !matches!(node.kind, FlowNodeKind::Start) {
                    if path.presence.is_none()
                        && let Some((syntax, slot)) = self.last_field_write(node.id, field)
                    {
                        path.presence = Some(self.write_presence(model, syntax, slot));
                    }
                    return None;
                }
                let presence = path.presence.unwrap_or(FieldPresence::Unknown);
                if presence == FieldPresence::MaybeAbsent {
                    result = Some(presence);
                    return Some(true);
                }
                if result.is_none() || presence == FieldPresence::Unknown {
                    result = Some(presence);
                }
                Some(false)
            },
        );
        match result {
            Some(FieldPresence::MaybeAbsent) => FieldPresence::MaybeAbsent,
            Some(FieldPresence::Present) if !stopped => FieldPresence::Present,
            _ => FieldPresence::Unknown,
        }
    }

    fn accept_guard(
        &self,
        model: &SemanticModel,
        local_writes: &mut HashMap<TextSize, bool>,
        path: &mut FieldPath,
        cond: LuaExpr,
        truthy: bool,
    ) -> bool {
        let Some((LuaExpr::NameExpr(name), truthy)) = normalize_condition(cond, truthy) else {
            return true;
        };
        let Some(decl) = name.get_name_text().and_then(|text| {
            self.facts
                .find_visible_decl_before_offset(&text, name.get_position())
        }) else {
            return true;
        };
        let offset = decl.name_range.start();
        if !decl.kind.is_local()
            || !*local_writes.entry(offset).or_insert_with(|| {
                let closure = LuaClosureId::from_node(name.syntax());
                // Captured writes can run at a call site with no assignment effect.
                self.tree.decl_assignment_flows(&decl.id).all(|flow| {
                    self.tree
                        .get_flow_node(flow)
                        .and_then(|node| node.kind.assignment_syntax())
                        .and_then(|syntax| syntax.to_node_from_root(&self.root))
                        .is_some_and(|node| LuaClosureId::from_node(&node) == closure)
                })
            })
        {
            return true;
        }
        let ty = if self.tree.has_decl_assignment(&decl.id) {
            Some(model.type_of_decl_at(&decl.id, name.get_position()))
        } else {
            model.type_of_decl(&decl.id)
        };
        if let Some(ty) = ty {
            if ty.is_always_truthy() {
                return truthy;
            }
            if ty.is_always_falsy() {
                return !truthy;
            }
        }
        let has_earlier_use = self
            .facts
            .references_to(decl)
            .next()
            .is_some_and(|id| id.get_range().start() < name.get_position());
        match path
            .guards
            .binary_search_by_key(&offset, |(position, _)| *position)
        {
            Ok(index) => {
                if path.guards[index].1 != truthy {
                    return false;
                }
                if !has_earlier_use {
                    path.guards.remove(index);
                }
            }
            Err(index) if has_earlier_use => path.guards.insert(index, (offset, truthy)),
            Err(_) => {}
        }
        true
    }

    fn write_presence(
        &self,
        model: &SemanticModel,
        syntax: LuaSyntaxId,
        slot: usize,
    ) -> FieldPresence {
        let Some(expr) = syntax.to_node_from_root(&self.root).and_then(LuaExpr::cast) else {
            return FieldPresence::Unknown;
        };
        let value = model
            .type_of_member_rhs(expr)
            .get_result_slot_type(slot)
            .unwrap_or(LuaType::Nil);
        type_eval::expand_alias_branches(model, &value)
            .map_or(FieldPresence::Unknown, |ty| FieldPresence::from_type(&ty))
    }

    fn last_field_write(&self, flow: FlowId, field: &LuaMemberKey) -> Option<(LuaSyntaxId, usize)> {
        // Lua stores parallel targets right to left. The first matching target
        // supplies the final value. Nested writes can share both root and key.
        self.tree.get_flow_effects(flow).iter().find_map(|effect| {
            let FlowEffect::AssignMember {
                owner,
                key,
                member,
                value_syntax,
                result_slot,
            } = effect
            else {
                return None;
            };
            (owner == self.decl
                && key == field
                && self
                    .facts
                    .is_direct_member(self.facts.member_by_id(member)?))
            .then_some((*value_syntax, *result_slot))
        })
    }
}

fn known_field_reference(facts: &FileFacts, node: LuaSyntaxNode, syntax: LuaSyntaxId) -> bool {
    let Some(index) = outer_parens(node).parent().and_then(LuaIndexExpr::cast) else {
        return false;
    };
    facts
        .member_use(index.get_syntax_id())
        .is_some_and(|access| access.root_syntax == Some(syntax) && !access.key.is_none())
        && index
            .get_index_token()
            .is_some_and(|token| !token.is_colon())
        && index.get_parent::<LuaFuncStat>().is_none()
}

fn outer_parens(mut node: LuaSyntaxNode) -> LuaSyntaxNode {
    while let Some(parent) = node.parent()
        && parent.kind() == LuaSyntaxKind::ParenExpr.into()
    {
        node = parent;
    }
    node
}

pub(super) fn receiver_assignment_keeps_value(
    model: &SemanticModel,
    decl: &SemanticId,
    value: &LuaExpr,
) -> bool {
    selected_receiver_name(model, value.clone())
        .is_some_and(|name| is_unasserted_self_assignment(model, decl, value, &name))
}

/// Follow short-circuit operands when literals or local types prove the choice.
fn selected_receiver_name(model: &SemanticModel, mut operand: LuaExpr) -> Option<LuaNameExpr> {
    let mut pending = Vec::new();
    'select: loop {
        operand = unparenthesized(operand)?;
        if let LuaExpr::BinaryExpr(binary) = operand {
            let op = binary.get_op_token()?.get_op();
            if !matches!(op, BinaryOperator::OpOr | BinaryOperator::OpAnd) {
                return None;
            }
            let (left, right) = binary.get_exprs()?;
            pending.push((op, right));
            operand = left;
            continue;
        }
        if !pending.is_empty() {
            let ty = match &operand {
                LuaExpr::LiteralExpr(literal) => literal_type(literal)?,
                LuaExpr::NameExpr(name) => {
                    let decl = model.resolve_name(name.get_position())?;
                    model.type_of_decl_at(&decl, name.get_position())
                }
                _ => return None,
            };
            let ty = type_eval::expand_alias_branches(model, &ty)?;
            let truthy = ty.is_always_truthy();
            if ty.is_never() || (!truthy && !ty.is_always_falsy()) {
                return None;
            }
            while let Some((op, right)) = pending.pop() {
                if truthy != (op == BinaryOperator::OpOr) {
                    operand = right;
                    continue 'select;
                }
            }
        }
        return match operand {
            LuaExpr::NameExpr(name) => Some(name),
            _ => None,
        };
    }
}

pub(super) fn member_type_after_receiver_assignment(
    model: &SemanticModel,
    access: Option<&LuaIndexExpr>,
    tree: &FlowTree,
    flow_id: FlowId,
    effects: &[FlowEffect],
) -> MemberTrace {
    let Some(path) = access
        .and_then(|access| model.member_use(access.get_syntax_id()))
        .and_then(|usage| usage.access_path.as_ref())
    else {
        return Ok(None);
    };
    let Some(rhs) = effects.iter().find_map(|effect| match effect {
        FlowEffect::AssignDecl { decl, value_syntax } if *decl == path.root => Some(*value_syntax),
        _ => None,
    }) else {
        return Ok(None);
    };
    if tree.has_condition() && !assignment_antecedent_reachable(model, tree, flow_id) {
        return Ok(Some(LuaType::Never));
    }
    if let Some(ty) = field_written_on_replacement(model, tree, flow_id, path, effects)? {
        return Ok(Some(ty));
    }
    let Some(receiver) = receiver_replacement_type(model, tree, flow_id, &path.root)? else {
        return Ok(None);
    };
    if let Some(ty) = replacement_field_type(model, receiver, &path.keys, Some(rhs.get_range()))? {
        return Ok(Some(ty));
    }
    let declared = (|| {
        model
            .file_facts()?
            .decl_by_id(&path.root)?
            .doc_type_syntax?;
        model.type_of_decl(&path.root)
    })();
    match declared {
        Some(declared) => replacement_field_type(model, declared, &path.keys, None),
        None => Ok(None),
    }
}

/// A field target on the RHS local still writes that table in a parallel assignment.
fn field_written_on_replacement(
    model: &SemanticModel,
    tree: &FlowTree,
    flow_id: FlowId,
    path: &AccessPath,
    effects: &[FlowEffect],
) -> MemberTrace {
    let source = (|| {
        if !effects
            .iter()
            .any(|effect| matches!(effect, FlowEffect::AssignMember { .. }))
        {
            return None;
        }
        let assign = flow_assign_stat(model, tree, flow_id)?;
        let (vars, values) = assign.get_var_and_expr_list();
        if vars
            .iter()
            .filter(|var| matches!(var, LuaVarExpr::IndexExpr(_)))
            .take(2)
            .count()
            != 1
        {
            return None;
        }
        let slot = assignment_target_index(model, &vars, &path.root)?;
        let LuaExpr::NameExpr(name) = unparenthesized(values.get(slot)?.clone())? else {
            return None;
        };
        let decl = model.resolve_name(name.get_position())?;
        (decl != path.root).then_some(decl)
    })();
    let (Some(source), Some(facts)) = (source, model.file_facts()) else {
        return Ok(None);
    };
    for effect in effects {
        let FlowEffect::AssignMember {
            member,
            value_syntax,
            result_slot,
            ..
        } = effect
        else {
            continue;
        };
        let Some(member) = facts.member_by_id(member) else {
            continue;
        };
        let MemberSource::Runtime { access } = member.source else {
            continue;
        };
        if facts
            .member_use(access)
            .and_then(|usage| usage.access_path.as_ref())
            .is_some_and(|target| {
                target.root == source && target.keys == path.keys && target.is_exact()
            })
        {
            let ty = member_assignment_value(model, *value_syntax)?;
            return Ok(Some(
                ty.get_result_slot_type(*result_slot)
                    .unwrap_or(LuaType::Nil),
            ));
        }
    }
    Ok(None)
}

/// The replacement value is shared by all field reads after this assignment.
fn receiver_replacement_type(
    model: &SemanticModel,
    tree: &FlowTree,
    flow_id: FlowId,
    decl: &SemanticId,
) -> MemberTrace {
    let key = (model.file_id(), flow_id, decl.clone());
    {
        let cache = model.cache.borrow();
        if let Some(entry) = cache.receiver_replacement.get(&key) {
            return Ok(entry.get(&cache).cloned().unwrap_or(Some(LuaType::Unknown)));
        }
    }
    let Some(assign) = flow_assign_stat(model, tree, flow_id) else {
        return Ok(None);
    };
    let (vars, values) = assign.get_var_and_expr_list();
    let Some(slot) = assignment_target_index(model, &vars, decl) else {
        return Ok(None);
    };
    let Some(value) = values.get(slot).or_else(|| values.last()) else {
        return Ok(None);
    };
    let result_slot = slot.saturating_sub(values.len() - 1);

    // A simultaneous field write may mutate an existing replacement through
    // another name. A table constructed here is distinct from those targets.
    let may_write_replacement = vars
        .iter()
        .any(|var| matches!(var, LuaVarExpr::IndexExpr(_)))
        && !matches!(unparenthesized(value.clone()), Some(LuaExpr::TableExpr(_)));

    let _query = cache::QueryCacheScope::new(&model.cache);
    model
        .cache
        .borrow_mut()
        .receiver_replacement
        .insert(key.clone(), cache::CacheEntry::InProgress);
    let revision = model.cache.borrow().revision();
    let replacement = if may_write_replacement
        || (result_slot == 0 && receiver_assignment_keeps_value(model, decl, value))
    {
        Ok(None)
    } else {
        member_assignment_value(model, value.get_syntax_id())
            .map(|ty| Some(ty.get_result_slot_type(result_slot).unwrap_or(LuaType::Nil)))
    };
    let mut cache = model.cache.borrow_mut();
    match &replacement {
        Ok(ty) => {
            let entry = cache::CacheEntry::finish(ty.clone(), cache.is_complete(revision));
            cache.receiver_replacement.insert(key, entry);
        }
        Err(_) => {
            cache.receiver_replacement.remove(&key);
        }
    }
    replacement
}

fn replacement_field_type(
    model: &SemanticModel,
    receiver: LuaType,
    keys: &[LuaMemberKey],
    rhs: Option<TextRange>,
) -> MemberTrace {
    let mut receivers = vec![receiver];
    for key in keys {
        let mut fields = Vec::new();
        // Member lookup can omit union branches that lack the key. A
        // replacement only proves a field type if every branch has that field.
        while let Some(receiver) = receivers.pop() {
            let Some(receiver) = type_eval::expand_alias_head(model, &receiver) else {
                return Ok(None);
            };
            match receiver {
                LuaType::Union(union) => receivers.extend(union.into_vec()),
                LuaType::MultiLineUnion(union) => receivers.extend(union.iter().cloned()),
                LuaType::Any | LuaType::Unknown => return Ok(None),
                receiver => {
                    let Some(field) = replacement_field_value(model, &receiver, key, rhs)? else {
                        return Ok(None);
                    };
                    fields.push(field);
                }
            }
        }
        receivers = fields;
    }
    let ty = LuaType::from_vec(receivers);
    Ok((!matches!(ty, LuaType::Any | LuaType::Unknown)).then_some(ty))
}

fn replacement_field_value(
    model: &SemanticModel,
    receiver: &LuaType,
    key: &LuaMemberKey,
    rhs: Option<TextRange>,
) -> MemberTrace {
    let Some(info) = member::member_info(model, receiver, key) else {
        return Ok(None);
    };
    // If this table was constructed in the RHS, its explicit field initializer
    // can itself read an earlier write. Use the same evaluator as field assignments.
    if let LuaType::TableConst(table) = receiver
        && table.file_id == model.file_id()
        && rhs.is_some_and(|rhs| rhs.contains_range(table.value))
        && let Some(id) = &info.id
        && let Some(member) = model.file_facts().and_then(|facts| facts.member_by_id(id))
        && model.is_initializer_table_field(member)
        && member.doc_type_syntax.is_none()
        && let Some(value) = member.value_syntax
        && let Some(ty) = field_rhs_flow_type(model, value)?
    {
        return Ok(ty.get_result_slot_type(0));
    }
    Ok(Some(info.typ))
}
