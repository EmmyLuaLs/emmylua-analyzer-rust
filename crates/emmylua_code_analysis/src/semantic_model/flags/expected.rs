//! Shared contextual types for literal diagnostics, editor hints and completions.
use crate::semantic_model::infer::overload::{CallArg, select_callable_all};
use crate::semantic_model::prelude::*;
use crate::semantic_model::table_constructor::{key_type, member_key, normalize_key_type};
use emmylua_parser::{BinaryOperator, LuaAst, LuaTableExpr};

impl SemanticModel<'_> {
    /// Get the rich projection of a parameter type from the callee's `---@param` doc source.
    pub fn declared_arg_type(&self, call: &LuaCallExpr, index: usize) -> Option<LuaType> {
        let id = match call.get_prefix_expr()? {
            LuaExpr::NameExpr(name) => self.resolve_name(name.get_position())?,
            LuaExpr::IndexExpr(index) => self.resolve_member(&index)?.member_id?,
            _ => return None,
        };
        let (file_id, closure) = self.versioned_signature_syntax(&id)?;
        let signature = self.file_facts_of(file_id)?.signature_by_closure(closure)?;
        // A colon call passes an implicit receiver. A colon declaration
        // omits that receiver from the list of written parameter names.
        let slot = index + usize::from(call.is_colon_call());
        let param_name = signature
            .param_names
            .get(slot.checked_sub(usize::from(signature.is_method))?)?;
        let (_, syntax) = signature
            .docs
            .as_ref()?
            .param_types
            .iter()
            .find(|(name, _)| name == param_name)?;
        let ty = self.project_doc_type(file_id, *syntax, &[]);
        (!matches!(ty, LuaType::Unknown)).then_some(ty)
    }

    /// Keep all viable parameter types. Table completion can merge shared
    /// fields, while an editor operation still requires a single flag enum.
    pub fn expected_argument_type(&self, call: &LuaCallExpr, index: usize) -> Option<LuaType> {
        let mut site = self.call_site_analysis(call);
        let slot = index + usize::from(site.colon_call);
        if site.candidates.len() > 1 {
            let mut args = site
                .arg_types
                .into_iter()
                .map(CallArg::new)
                .collect::<Vec<_>>();
            let select = |args: &[CallArg]| {
                select_callable_all(
                    self,
                    &site.candidates,
                    args,
                    site.colon_call,
                    Some(&site.receiver_ty),
                )
            };
            let mut matches = select(&args);
            // An incomplete mask may not match yet. Use the other arguments
            // to find a target and keep tied signatures ambiguous.
            if matches.is_empty() {
                if let Some(arg) = args.get_mut(index) {
                    *arg = CallArg::new(LuaType::Unknown);
                }
                matches = select(&args);
            }
            let types = matches
                .iter()
                .map(|(fun, _)| fun.get_variadic_params().get_type(slot).cloned())
                .collect::<Option<Vec<_>>>()?;
            return (!types.is_empty()).then(|| LuaType::from_vec(types));
        }

        let fun = self
            .inferred_call_doc_function(call.get_syntax_id())
            .or_else(|| site.candidates.pop())?;
        let ty = fun.get_variadic_params().get_type(slot)?.clone();
        if ty == LuaType::Table
            && let Some(rich) = self.declared_arg_type(call, index)
        {
            return Some(rich);
        }
        Some(ty)
    }

    /// Follow the target type through a call, assignment, return or nested
    /// table literal before widening the value or resolving aliases.
    pub(crate) fn expected_literal_type(&self, expr: &LuaExpr, depth: usize) -> Option<LuaType> {
        if depth >= 64 {
            return None;
        }
        let id = expr.get_syntax_id();
        match LuaAst::cast(expr.syntax().parent()?)? {
            LuaAst::LuaParenExpr(paren) => {
                self.expected_literal_type(&LuaExpr::ParenExpr(paren), depth + 1)
            }
            LuaAst::LuaLocalStat(_) => {
                let decl = self.file_facts()?.decl_by_value_syntax(id)?;
                self.type_of_decl(&decl.id)
            }
            LuaAst::LuaAssignStat(assign) => {
                let (vars, values) = assign.get_var_and_expr_list();
                let index = values
                    .iter()
                    .position(|value| value.get_syntax_id() == id)?;
                Some(self.assignment_target_type(&vars.get(index)?.to_expr()))
            }
            LuaAst::LuaCallArgList(list) => {
                let call = list.get_parent::<LuaCallExpr>()?;
                let index = list.get_args().position(|arg| arg.get_syntax_id() == id)?;
                self.expected_argument_type(&call, index)
            }
            LuaAst::LuaTableField(field) if field.get_value_expr()?.get_syntax_id() == id => {
                let table = field.get_parent::<LuaTableExpr>()?;
                let facts = self.file_facts()?;
                // These literals define the flags themselves. Editing one as
                // a mask would silently change the meaning of every use.
                let owner = LuaSyntaxId::from_node(&table.syntax().parent()?);
                if facts
                    .type_def_by_owner_syntax(owner)
                    .is_some_and(|def| def.kind == TypeDefKind::Enum)
                {
                    return None;
                }
                let member = facts.member_by_value_syntax(id)?;
                if let Some(doc) = member.doc_type_syntax {
                    return Some(self.doc_type_lua(doc));
                }
                let owner = self.expected_literal_type(&LuaExpr::TableExpr(table), depth + 1)?;
                let key = match member.source {
                    MemberSource::TableField {
                        key_expr: Some(expr),
                    } => normalize_key_type(self.type_of_expr_at(expr, expr.get_range().start())),
                    _ => member.key.to_index_type()?,
                };
                self.expected_member(&owner, &key)
            }
            LuaAst::LuaReturnStat(stat) => {
                let index = stat
                    .get_expr_list()
                    .position(|value| value.get_syntax_id() == id)?;
                let closure = stat.ancestors::<LuaClosureExpr>().next()?;
                let signature = self
                    .file_facts()?
                    .signature_by_closure(closure.get_syntax_id())?;
                Some(self.doc_type_lua(*signature.docs.as_ref()?.returns.get(index)?))
            }
            // The opposite operand can supply the expected flag type.
            LuaAst::LuaBinaryExpr(binary)
                if matches!(
                    binary.get_op_token()?.get_op(),
                    BinaryOperator::OpBAnd
                        | BinaryOperator::OpBOr
                        | BinaryOperator::OpBXor
                        | BinaryOperator::OpEq
                        | BinaryOperator::OpNe
                ) =>
            {
                let (left, right) = binary.get_exprs()?;
                let other = if left.get_syntax_id() == id {
                    right
                } else {
                    left
                };
                let ty = self.type_of_expr_node(&other).get_result_slot_type(0)?;
                Some(self.mask_operand(&other, ty))
            }
            _ => None,
        }
    }

    /// Assignments use the target's contract, even if a different enum
    /// supplied a compatible literal to the initializer.
    pub fn assignment_target_type(&self, target: &LuaExpr) -> LuaType {
        if let LuaExpr::NameExpr(name) = target
            && let Some(decl) = self.resolve_name(name.get_position())
        {
            return self.type_of_decl_assign_target_at(&decl, name.get_position());
        }
        if let LuaExpr::IndexExpr(index) = target
            && let Some(ty) = self.declared_index_type(index)
        {
            return ty;
        }
        self.type_of_expr(target.get_syntax_id())
    }

    pub(crate) fn declared_index_type(&self, index: &LuaIndexExpr) -> Option<LuaType> {
        let mut keys = vec![index.get_index_key()?];
        let mut prefix = index.get_prefix_expr()?;
        while let LuaExpr::IndexExpr(inner) = prefix {
            keys.push(inner.get_index_key()?);
            prefix = inner.get_prefix_expr()?;
        }
        let mut owner = match &prefix {
            LuaExpr::NameExpr(name) => self.type_of_decl_assign_target_at(
                &self.resolve_name(name.get_position())?,
                name.get_position(),
            ),
            _ => self.type_of_expr_at(prefix.get_syntax_id(), prefix.get_position()),
        };
        for key in keys.into_iter().rev() {
            if matches!(
                owner,
                LuaType::TableConst(_) | LuaType::Table | LuaType::Any | LuaType::Unknown
            ) {
                return None;
            }
            owner = self.expected_member(&owner, &key_type(self, key).ok()?)?;
        }
        Some(owner)
    }

    fn expected_member(&self, ty: &LuaType, key: &LuaType) -> Option<LuaType> {
        let ty = type_eval::expand_alias_branches(self, ty)?;
        let map_value = |params: &[LuaType]| {
            let [key_ty, value] = params else {
                return None;
            };
            self.type_check(key, key_ty).then(|| value.clone())
        };
        let element = |ty: &LuaType| match ty {
            LuaType::Generic(generic) if generic.get_base_type_id().get_name() == "table" => {
                map_value(generic.get_params())
            }
            LuaType::TableGeneric(params) => map_value(params),
            LuaType::Array(array) if key.is_integer() => Some(array.get_base().clone()),
            LuaType::Tuple(tuple) => tuple
                .get_type(
                    usize::try_from(key.as_integer_const()?)
                        .ok()?
                        .checked_sub(1)?,
                )
                .cloned(),
            _ => self.member_type(ty, &member_key(key)?),
        };
        match &ty {
            LuaType::Union(items) => {
                let branches = items
                    .iter()
                    .filter(|ty| !ty.is_nil())
                    .map(element)
                    .collect::<Option<Vec<_>>>()?;
                (!branches.is_empty()).then(|| LuaType::from_vec(branches))
            }
            _ => element(&ty),
        }
    }
}
