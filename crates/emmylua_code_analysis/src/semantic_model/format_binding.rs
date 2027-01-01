//! Resolve calls with a FormatString parameter and the values each directive consumes.

use emmylua_parser::{
    BinaryOperator, LuaAstToken, LuaCallArgList, LuaNumberToken, LuaStringToken, UnaryOperator,
};

use super::infer::callable::CallableCandidateSet;
use super::infer::overload::{CallArg, select_callable_all};
use super::infer::vm::InferVm;
use super::prelude::*;
use super::result_pack::{ResultPack, can_expand_results};
use crate::LuaTypeIdentifier;
use crate::check::checker::param_count::first_param_is_self;
use crate::format_string::{Value, version};
use crate::semantic_db::flow::{FlowAntecedent, FlowEffect, FlowId, FlowNodeKind, LuaClosureId};

impl SemanticModel<'_> {
    /// Yield the argument, its source expression and the type for each conversion.
    /// Only a trailing call or vararg can supply multiple values or an open tail.
    pub fn format_operands<'a>(
        &'a self,
        args: &'a [LuaExpr],
    ) -> impl Iterator<Item = (&'a LuaExpr, LuaExpr, LuaType)> {
        args.iter().enumerate().flat_map(move |(index, expr)| {
            let expands = index + 1 == args.len() && can_expand_results(expr);
            let source = self.format_operand_source(expr);
            // A read can be narrowed past the original field type. Otherwise,
            // use the reaching value or the union of competing writes.
            let read_matches_base = || {
                self.type_of_expr_node(expr)
                    == self.type_of_expr_at(expr.get_syntax_id(), expr.get_position())
            };
            let field = matches!(expr, LuaExpr::IndexExpr(_));
            let pack = match &source {
                Err(ty) if read_matches_base() => ResultPack::from_type(ty, None),
                Ok(value)
                    if matches!(value, LuaExpr::LiteralExpr(_))
                        || (field && value != expr && read_matches_base()) =>
                {
                    ResultPack::from_expr(self, value)
                }
                _ => ResultPack::from_expr(self, expr),
            };
            let source = source.unwrap_or_else(|_| expr.clone());
            // An unresolved call may return multiple values. A single declared
            // `any` or `unknown` still occupies exactly one slot.
            let open = expands
                && pack.bounds().1 == Some(1)
                && match pack.slot(0, false) {
                    Some(LuaType::Unknown | LuaType::Any) => !self.format_declares_one_result(expr),
                    Some(LuaType::Call(call)) => matches!(
                        call.get_call_kind(),
                        LuaAliasCallKind::Unpack | LuaAliasCallKind::Select
                    ),
                    _ => false,
                };
            (0..).map_while(move |slot| {
                let mut ty = if open {
                    LuaType::Unknown
                } else if expands {
                    pack.slot(slot, false)?
                } else if slot == 0 {
                    pack.slot(0, true).unwrap_or(LuaType::Nil)
                } else {
                    return None;
                };
                if let LuaType::FloatConst(value) = &mut ty
                    && let Some(literal) = self.format_float_literal(source.clone())
                {
                    *value = literal;
                }
                Some((expr, source.clone(), ty))
            })
        })
    }

    // Formatting needs all significant digits. Read the exponent together
    // with the significand so that 5e-324, for example, doesn't round to zero.
    fn format_float_literal(&self, mut source: LuaExpr) -> Option<f64> {
        let mut negative = false;
        while let LuaExpr::UnaryExpr(unary) = source {
            if unary.get_op_token()?.get_op() != UnaryOperator::OpUnm {
                return None;
            }
            negative = !negative;
            source = self.format_operand_source(&unary.get_expr()?).ok()?;
        }
        let number = source.token::<LuaNumberToken>()?;
        let text = number.get_text();
        let value = if text.contains('_') {
            Value::String(&text.replace('_', "")).number_for(&version(self))?
        } else {
            Value::String(text).number_for(&version(self))?
        };
        Some(if negative { -value } else { value })
    }

    fn format_declares_one_result(&self, expr: &LuaExpr) -> bool {
        let LuaExpr::CallExpr(call) = expr else {
            return false;
        };
        let Some(callee) = call.get_prefix_expr().and_then(flow::unparenthesized) else {
            return false;
        };
        let opaque = |ty: &LuaType| matches!(ty, LuaType::Any | LuaType::Unknown);
        let source = self.format_operand_source(&callee).unwrap_or(callee);
        let closure = if let LuaExpr::ClosureExpr(expr) = &source {
            Some((self.file_id(), expr.get_syntax_id()))
        } else {
            flow::resolve_callee_closure(self, &source)
        };
        if let Some((file, closure)) = closure
            && let Some(facts) = self.file_facts_of(file)
        {
            let model = self.model_for(file);
            let declares_one = |syntax| {
                let functions =
                    infer::vm::expand_callable_types_in_model(&model, &model.doc_type_lua(syntax));
                matches!(functions.as_slice(), [fun] if opaque(fun.get_ret()))
            };
            if let Some(docs) = facts
                .signature_by_closure(closure)
                .and_then(|sig| sig.docs.as_ref())
            {
                if let [result] = docs.returns.as_slice() {
                    return opaque(&model.doc_type_lua(*result));
                }
                if !docs.overloads.is_empty() {
                    return docs.overloads.iter().copied().all(declares_one);
                }
            }
            let annotation = facts
                .decl_by_value_syntax(closure)
                .and_then(|decl| decl.doc_type_syntax)
                .or_else(|| {
                    facts
                        .member_by_value_syntax(closure)
                        .and_then(|field| field.doc_type_syntax)
                });
            return annotation.is_some_and(declares_one);
        }
        self.inferred_call_doc_function(call.get_syntax_id())
            .is_some_and(|fun| opaque(fun.get_ret()))
    }

    /// Return the arguments formatted by a string literal bound to a
    /// `FormatString` parameter. An empty list is a valid format call.
    pub fn format_string_args(&self, literal: &LuaStringToken) -> Option<Vec<LuaExpr>> {
        let (call, skip) = self.format_call(literal, false)?;
        Some(call.get_args_list()?.get_args().skip(skip).collect())
    }

    /// Completion can suggest conversions in a single piece of a concatenation.
    /// Hover and diagnostics need the entire pattern to match conversions to values.
    pub fn is_format_string_fragment(&self, literal: &LuaStringToken) -> bool {
        self.format_call(literal, true).is_some()
    }

    fn format_call(
        &self,
        literal: &LuaStringToken,
        allow_concat: bool,
    ) -> Option<(LuaCallExpr, usize)> {
        let mut expr = literal.get_parent::<LuaExpr>()?;
        while let Some(parent) = expr.get_parent::<LuaExpr>() {
            match &parent {
                LuaExpr::ParenExpr(_) => {}
                LuaExpr::BinaryExpr(binary)
                    if allow_concat
                        && binary.get_op_token()?.get_op() == BinaryOperator::OpConcat => {}
                _ => break,
            }
            expr = parent;
        }

        // Count actual arguments including Lua's implicit colon receiver.
        // The receiver can itself be the pattern, as in ("%s"):format(value).
        let (call, index, skip) = if let Some(list) = expr.get_parent::<LuaCallArgList>() {
            let call = list.get_parent::<LuaCallExpr>()?;
            let offset = list.get_args().position(|arg| arg == expr)?;
            let index = offset + usize::from(call.is_colon_call());
            (call, index, offset + 1)
        } else {
            let member = expr.get_parent::<LuaIndexExpr>()?;
            let call = member.get_parent::<LuaCallExpr>()?;
            if !call.is_colon_call() || member.get_prefix_expr()? != expr {
                return None;
            }
            (call, 0, 0)
        };

        let callee = flow::unparenthesized(call.get_prefix_expr()?)?;
        let candidates = self.format_call_candidates(&callee, skip == 0)?;
        self.matches_format_parameter(&call, &callee, index, candidates)
            .then_some((call, skip))
    }

    fn matches_format_parameter(
        &self,
        call: &LuaCallExpr,
        callee: &LuaExpr,
        index: usize,
        mut candidates: Vec<LuaFunctionType>,
    ) -> bool {
        let parameter = |fun: &LuaFunctionType| {
            let implicit_self = fun.is_colon_define() && !first_param_is_self(fun);
            let slot = index.checked_sub(usize::from(implicit_self))?;
            let ty = fun.get_params().get(slot)?.1.as_ref()?;
            Some((slot, format_type(self, ty)?))
        };
        let overloaded = candidates.len() > 1;
        let mut marked = 0;
        for fun in &mut candidates {
            let Some((slot, ty)) = parameter(fun) else {
                continue;
            };
            marked += 1;
            // The overload matcher expands one alias level. Unwrap longer
            // chains in the format slot without changing unrelated signatures.
            if overloaded && fun.get_params()[slot].1.as_ref() != Some(&ty) {
                let mut params = fun.get_params().to_vec();
                params[slot].1 = Some(ty);
                *fun = LuaFunctionType::new(
                    fun.get_async_state(),
                    fun.is_colon_define(),
                    fun.is_variadic(),
                    params,
                    fun.get_ret().clone(),
                    Some(fun.get_generic_params().to_vec()),
                );
            }
        }
        if marked == 0 || marked == candidates.len() {
            return marked != 0;
        }

        // Infer arguments only when overloads disagree. A tie with a plain
        // string parameter must not turn an ordinary string into a pattern.
        let Some(list) = call.get_args_list() else {
            return false;
        };
        let args: Vec<_> = list
            .get_args()
            .map(|arg| CallArg::new(self.type_of_expr_at(arg.get_syntax_id(), arg.get_position())))
            .collect();
        let receiver = match callee {
            LuaExpr::IndexExpr(member) if call.is_colon_call() => member
                .get_prefix_expr()
                .map(|prefix| self.type_of_expr_node(&prefix)),
            _ => None,
        };
        let best = select_callable_all(
            self,
            &candidates,
            &args,
            call.is_colon_call(),
            receiver.as_ref(),
        );
        !best.is_empty() && best.iter().all(|(fun, _)| parameter(fun).is_some())
    }

    fn format_call_candidates(
        &self,
        callee: &LuaExpr,
        literal_receiver: bool,
    ) -> Option<Vec<LuaFunctionType>> {
        let mut expr = callee.clone();
        let mut aliases = Vec::new();
        let mut functions = loop {
            if let LuaExpr::IndexExpr(index) = &expr {
                let prefix = flow::unparenthesized(index.get_prefix_expr()?)?;
                let key = &self.member_use(index.get_syntax_id())?.key;

                // The string metatable indexes the same library table as
                // string.format, even when a local shadows its global name.
                let string_method = literal_receiver && expr == *callee;
                let root = if string_method {
                    self.global_decl("string")
                } else {
                    self.format_library_root(prefix.clone())
                };
                if let Some(root) = root {
                    // Follow a saved value at its initializer, before later writes.
                    if let Some(value) = self.format_member_value(index, &root, key).ok()? {
                        if let Some(functions) = self.format_assigned_functions(&value) {
                            break functions;
                        }
                        expr = flow::unparenthesized(value)?;
                        continue;
                    }
                    // After a table replacement, name lookup can still find a
                    // standard method. Prefer the new table's declared field.
                    if matches!(root, SemanticId::Member(_)) {
                        let member = self.resolve_member(index)?;
                        if is_std_resource(self, member.file_id?) {
                            return None;
                        }
                        if let Some(LuaType::DocFunction(fun)) = member.member_type(self) {
                            break vec![(*fun).clone()];
                        }
                    }
                    // An alias of an imported library still needs the original
                    // receiver to look up members defined in another file.
                    if !string_method && self.resolve_local_name(prefix.get_position()).is_some() {
                        let receiver = AccessPath {
                            root,
                            keys: Vec::new(),
                        };
                        let vm = InferVm::new(self, &[]);
                        let functions: Vec<_> = self
                            .members_of_receiver_key(&receiver, key)
                            .iter()
                            .filter_map(|member| {
                                vm.callable_candidates_for_owner_single(&member.id)
                            })
                            .flatten()
                            .collect();
                        if !functions.is_empty() {
                            break functions;
                        }
                    }
                }

                // A factory result or replacement table needs its current type.
                // Static member lookup can still see methods on the old table.
                let receiver = if string_method {
                    Some(LuaType::String)
                } else if matches!(prefix, LuaExpr::CallExpr(_)) {
                    self.type_of_expr_node(&prefix).get_result_slot_type(0)
                } else if let LuaExpr::NameExpr(name) = &prefix
                    && let Some(owner) = self.resolve_local_name(name.get_position())
                    && self
                        .flow_tree()?
                        .latest_decl_assignment(&owner, name.get_position())
                        .is_some()
                {
                    Some(self.type_of_decl_at(&owner, name.get_position()))
                } else {
                    None
                };
                if let Some(ty) = receiver {
                    break CallableCandidateSet::from_prefix_type(self, &ty, key).into_candidates();
                }
            }

            // Static lookup can pick up a field definition written after
            // the function was saved. Follow the captured value first.
            if let Some((owner, original, value @ (LuaExpr::NameExpr(_) | LuaExpr::IndexExpr(_)))) =
                self.format_name_value(&expr).ok()?
                && self
                    .flow_tree()?
                    .latest_decl_assignment(&owner, expr.get_position())
                    .is_none()
            {
                aliases.push((owner, original, expr.get_position()));
                expr = value;
                continue;
            }
            let candidates = self.callable_candidates_for_expr(&expr);
            if candidates.is_empty() && matches!(expr, LuaExpr::NameExpr(_)) {
                // A parameter declared through a named function alias has no
                // closure signature. Expand the alias on its current value.
                let ty = self.type_of_expr_node(&expr);
                break infer::vm::expand_callable_types_in_model(self, &ty);
            }
            break candidates;
        };

        for (owner, original, offset) in aliases.into_iter().rev() {
            functions =
                flow::original_decl_signatures_at(self, &owner, original, offset, functions);
            if functions.is_empty() {
                return None;
            }
        }
        Some(functions)
    }

    /// An assignment's parameter docs belong to this particular write,
    /// including any function type or overloads declared on the field.
    fn format_assigned_functions(&self, value: &LuaExpr) -> Option<Vec<LuaFunctionType>> {
        let field = self
            .file_facts()?
            .member_by_value_syntax(value.get_syntax_id())?;
        if let Some(syntax) = field.doc_type_syntax {
            let ty = self.doc_type_lua(syntax);
            return Some(infer::vm::expand_callable_types_in_model(self, &ty));
        }
        InferVm::new(self, &[]).callable_candidates_for_owner_single(&field.id)
    }

    /// Recover a constant's source, including its original string bytes
    /// and numeric expression. Each step must precede the reference to it.
    /// When paths disagree, only their combined type is available.
    fn format_operand_source(&self, expr: &LuaExpr) -> Result<LuaExpr, LuaType> {
        let mut expr = expr.clone();
        loop {
            let next = match &expr {
                LuaExpr::ParenExpr(paren) => paren.get_expr(),
                LuaExpr::IndexExpr(index) => {
                    let owner = index
                        .get_prefix_expr()
                        .and_then(flow::unparenthesized)
                        .and_then(|prefix| self.format_library_root(prefix));
                    let field = self.member_use(index.get_syntax_id());
                    match (owner, field) {
                        (Some(owner), Some(field)) => {
                            self.format_member_value(index, &owner, &field.key)?
                        }
                        _ => None,
                    }
                }
                _ => self.format_name_value(&expr)?.map(|(_, _, value)| value),
            };
            let Some(next) = next else { return Ok(expr) };
            expr = next;
        }
    }

    fn format_name_value(
        &self,
        expr: &LuaExpr,
    ) -> Result<Option<(SemanticId, LuaSyntaxId, LuaExpr)>, LuaType> {
        let Some((owner, source, value)) = self.format_local_assignment(expr) else {
            return Ok(None);
        };
        let tree = self.flow_tree().ok_or(LuaType::Unknown)?;
        let offset = expr.get_position();
        let writes = tree
            .decl_assignment_flows(&owner)
            .filter_map(|id| tree.get_flow_node(id)?.kind.assignment_syntax());
        for write in writes {
            if write.get_range().end() > offset
                || write.get_range().contains_range(source.get_range())
            {
                continue;
            }
            let node = write
                .to_node_from_root(&expr.get_root())
                .ok_or(LuaType::Unknown)?;
            let writer = LuaClosureId::from_node(&node);
            if !writer.get_range().contains(offset)
                && self.format_capture_may_run(writer, source.get_range().end(), offset)
            {
                return Err(LuaType::Unknown);
            }
        }
        Ok(Some((owner, source, value)))
    }

    // The caller's flow tree omits writes in nested functions. Check for a
    // reference to the writer between the assignment and the read.
    fn format_capture_may_run(
        &self,
        writer: LuaClosureId,
        since: TextSize,
        offset: TextSize,
    ) -> bool {
        let Some(decl) = self
            .file_facts()
            .and_then(|facts| facts.decl_by_value_range(writer.get_range()))
            .filter(|decl| decl.kind.is_local())
        else {
            return true;
        };
        self.decl_references(&decl.id)
            .iter()
            .any(|id| since <= id.get_range().start() && id.get_range().end() <= offset)
    }

    /// Only follow unannotated names in this file, always to an earlier expression.
    fn format_local_assignment(
        &self,
        expr: &LuaExpr,
    ) -> Option<(SemanticId, LuaSyntaxId, LuaExpr)> {
        let LuaExpr::NameExpr(name) = expr else {
            return None;
        };
        let owner = self.resolve_local_name(name.get_position())?;
        let decl = self.file_facts()?.decl_by_id(&owner)?;
        if !matches!(
            decl.kind,
            DeclKind::Local { is_iter: false, .. } | DeclKind::Global
        ) || decl.doc_type_syntax.is_some()
            || decl.multi_return_index.is_some_and(|i| i != 0)
        {
            return None;
        }
        let offset = name.get_position();
        let tree = self.flow_tree()?;
        let syntax = if tree.latest_decl_assignment(&owner, offset).is_none() {
            decl.value_expr_syntax?
        } else {
            self.format_reaching_value(&tree, offset, decl.value_expr_syntax, |id| {
                tree.get_flow_effects(id)
                    .iter()
                    .find_map(|effect| match effect {
                        FlowEffect::AssignDecl { decl, value_syntax } if decl == &owner => {
                            Some(Some(*value_syntax))
                        }
                        _ => None,
                    })
            })
            .ok()??
        };
        if syntax.get_range().end() > offset {
            return None;
        }
        let value = LuaExpr::cast(syntax.to_node_from_root(&name.get_root())?)?;
        // In a, b = f(), the ordinary flow analysis handles the second result or nil.
        if let Some(assign) = value.get_parent::<LuaAssignStat>() {
            let (vars, values) = assign.get_var_and_expr_list();
            if vars.len() > values.len()
                && flow::assignment_target_index(self, &vars, &owner)? >= values.len()
            {
                return None;
            }
        }
        Some((owner, syntax, flow::unparenthesized(value)?))
    }

    /// Follow aliases to a table literal in this file or a library declaration.
    fn format_library_root(&self, mut expr: LuaExpr) -> Option<SemanticId> {
        while let LuaExpr::NameExpr(name) = &expr {
            let offset = name.get_position();
            if self.resolve_local_name(offset).is_none() {
                return self.resolve_name(offset);
            }
            let (_, _, value) = self.format_name_value(&expr).ok()??;
            if matches!(value, LuaExpr::TableExpr(_)) {
                // Every table literal has its own identity, even after a reassignment.
                return Some(SemanticId::member(self.file_id(), value.get_range()));
            }
            expr = value;
        }
        None
    }

    /// Stop each reachable path at the nearest write. Different sources
    /// can give the same inferred type but have different bytes or signatures.
    /// A write without its own expression, such as t.b in a, t.b = f(), is Some(None).
    fn format_reaching_value(
        &self,
        tree: &FlowTree,
        offset: TextSize,
        initial: Option<LuaSyntaxId>,
        write: impl Fn(FlowId) -> Option<Option<LuaSyntaxId>>,
    ) -> Result<Option<LuaSyntaxId>, LuaType> {
        let start = FlowAntecedent::Single(tree.get_flow_id_at(offset).ok_or(LuaType::Unknown)?);
        let mut sources = Vec::new();
        let incomplete = flow::branch_path_reachable(self, tree, Some(&start), (), |node, _, _| {
            let value = match write(node.id) {
                Some(_) if !flow::assignment_antecedent_reachable(self, tree, node.id) => {
                    return Some(false);
                }
                // Stop here so an earlier literal cannot override the assigned result.
                Some(None) => return Some(true),
                Some(value) => value,
                None if matches!(node.kind, FlowNodeKind::Start) => initial,
                None => return None,
            };
            sources.push(value);
            Some(false)
        });
        if incomplete || sources.is_empty() {
            return Err(LuaType::Unknown);
        }
        if let [one] = sources.as_slice() {
            return Ok(*one);
        }
        Err(LuaType::union(sources.into_iter().map(|source| {
            let Some(id) = source else {
                return LuaType::Unknown;
            };
            self.type_of_expr_at(id, id.get_range().start())
                .get_result_slot_type(0)
                .unwrap_or(LuaType::Nil)
        })))
    }

    /// Follow a field only when all reachable paths agree on its value.
    /// An absent value leaves the ordinary member lookup in charge. A
    /// disagreement must suppress format tooling even if one path is marked.
    fn format_member_value(
        &self,
        index: &LuaIndexExpr,
        library: &SemanticId,
        key: &LuaMemberKey,
    ) -> Result<Option<LuaExpr>, LuaType> {
        let facts = self.file_facts().ok_or(LuaType::Unknown)?;
        let root = index.get_root();
        let offset = index.get_position();
        let tree = self.flow_tree().ok_or(LuaType::Unknown)?;
        let mut initial = None;
        let mut writes = HashMap::new();
        let mut captured = Vec::new();
        let record = |field: &Member| {
            if field
                .value_syntax
                .is_some_and(|id| id.get_range().end() > offset)
            {
                return;
            }
            match field.source {
                MemberSource::TableField { .. } if field.owner == *library => {
                    initial = field.value_syntax;
                }
                MemberSource::Runtime { access } if access.get_range().end() <= offset => {
                    let Some(write) = access.to_node_from_root(&root).and_then(LuaIndexExpr::cast)
                    else {
                        return;
                    };
                    let Some(receiver) = write.get_prefix_expr().and_then(flow::unparenthesized)
                    else {
                        return;
                    };
                    if self.format_library_root(receiver).as_ref() != Some(library) {
                        return;
                    }
                    let writer = LuaClosureId::from_node(write.syntax());
                    if !writer.get_range().contains(offset) {
                        captured.push(writer);
                    } else if let Some(flow) = tree
                        .latest_member_assignment(&field.id, offset)
                        .map(|(_, id)| id)
                        // Named methods have a flow node but no assignment event.
                        .or_else(|| tree.get_flow_id(access))
                    {
                        writes.insert(flow, field.value_syntax);
                    }
                }
                _ => {}
            }
        };
        match key {
            LuaMemberKey::Name(name) => facts.members_named(name).for_each(record),
            // Integer writes can use a different local name for the same table.
            // The receiver check above resolves those aliases at each write.
            LuaMemberKey::Integer(_) => facts
                .members
                .iter()
                .filter(|member| member.key == *key)
                .for_each(record),
            _ => return Ok(None),
        }

        let value = if writes.is_empty() {
            initial
        } else {
            self.format_reaching_value(&tree, offset, initial, |flow| writes.get(&flow).copied())?
        };
        // A library member has no initializer here, but a closure can still replace it.
        let since = value.map(|id| id.get_range().end()).unwrap_or_default();
        if captured
            .into_iter()
            .any(|writer| self.format_capture_may_run(writer, since, offset))
        {
            return Err(LuaType::Unknown);
        }
        let Some(value) = value else { return Ok(None) };
        let expr = value
            .to_node_from_root(&root)
            .and_then(LuaExpr::cast)
            .ok_or(LuaType::Unknown)?;
        Ok(Some(expr))
    }
}

pub(super) fn is_format_marker(model: &SemanticModel, ty: &LuaType) -> bool {
    matches!(ty, LuaType::Ref(id)
        if matches!(id.get_id(), LuaTypeIdentifier::Global(name) if name == "std.FormatString")
            && model.type_def_of(id).is_some_and(|def| is_std_resource(model, def.file_id)))
}

/// Keep the marker while resolving aliases, including optional parameters.
fn format_type(model: &SemanticModel, ty: &LuaType) -> Option<LuaType> {
    let expanded = match ty {
        LuaType::Ref(_) | LuaType::Generic(_) | LuaType::Union(_) => {
            type_eval::expand_alias_branches_until(model, ty, is_format_marker)?
        }
        LuaType::MultiLineUnion(types) => {
            return types
                .iter()
                .any(|part| format_type(model, part).is_some())
                .then(|| ty.clone());
        }
        _ => return None,
    };
    let marked = match &expanded {
        LuaType::Union(types) => types.iter().any(|ty| is_format_marker(model, ty)),
        ty => is_format_marker(model, ty),
    };
    marked.then_some(expanded)
}

fn is_std_resource(model: &SemanticModel, file: FileId) -> bool {
    // Bundled translations can be loaded outside the active locale's std root.
    model.is_std_file(file)
        || model
            .file_path_of(file)
            .is_some_and(|path| model.db().protected_paths().contains(&path))
}

#[cfg(test)]
mod tests;
