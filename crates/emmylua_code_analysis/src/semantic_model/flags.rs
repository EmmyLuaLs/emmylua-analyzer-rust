//! Integer flag enumerations. Mask construction is syntax-only so it cannot
//! re-enter member inference while a table initializer is being analysed.
use super::prelude::*;
use super::render::write_escaped_string;
use emmylua_parser::{
    BinaryOperator, LuaAst, LuaAstToken, LuaBinaryExpr, LuaLexer, LuaTableExpr, LuaTokenKind,
    PathTrait,
};

mod expected;
mod runtime;
mod value;

pub(super) use runtime::FlagWrites;
pub(super) use value::bitwise;

/// Operators for which either operand can supply the flag type of the other.
pub(crate) fn checked_operator(binary: &LuaBinaryExpr) -> Option<BinaryOperator> {
    let op = binary.get_op_token()?.get_op();
    match op {
        BinaryOperator::OpBOr
        | BinaryOperator::OpBAnd
        | BinaryOperator::OpBXor
        | BinaryOperator::OpEq
        | BinaryOperator::OpNe => Some(op),
        _ => None,
    }
}

#[derive(Debug)]
pub struct FlagMember {
    pub key: LuaMemberKey,
    pub value: i64,
    pub id: SemanticId,
}

impl FlagMember {
    /// Render the same Lua expression in hover and completion. Preserve
    /// numeric keys and quote names that cannot follow a dot, including keywords.
    pub fn access(&self, model: &SemanticModel, table: &str) -> String {
        let Some(name) = self.key.name() else {
            return format!("{table}{}", self.key.to_path());
        };
        if name.is_ascii() && LuaLexer::is_identifier(name, Default::default()) {
            return format!("{table}.{name}");
        }
        // A byte escape such as "\xff" need not be the UTF-8 encoding of
        // the displayed key. Reuse the actual source literal in that case.
        if !name.is_ascii()
            && let SemanticId::Member(member) = &self.id
            && let Some(document) = model.document(member.file_id)
        {
            let raw = document.get_text_slice(member.key_range);
            if raw.starts_with(['\'', '"', '(']) && raw.contains('\\') {
                return format!("{table}[{raw}]");
            }
        }
        let mut text = format!("{table}[");
        write_escaped_string(name, &mut text).expect("writing to a String");
        text.push(']');
        text
    }

    /// A zero-valued member denotes no flags. Composite members require all
    /// their bits, including for negative masks in Lua's 64-bit integers.
    pub fn is_set(&self, value: i64) -> bool {
        if self.value == 0 {
            value == 0
        } else {
            value & self.value == self.value
        }
    }
}

#[derive(Debug)]
pub struct FlagEnum {
    pub id: LuaTypeDeclId,
    pub name: String,
    pub mask: i64,
    pub members: Vec<FlagMember>,
    /// Local tables in metadata files only describe the numeric constants.
    runtime_name: Option<String>,
    runtime_local: Option<SemanticId>,
    defined_in: FileId,
    defined_at: TextSize,
    stable_at_export: std::cell::OnceCell<bool>,
}

impl FlagEnum {
    pub fn contains(&self, value: i64) -> bool {
        value & !self.mask == 0
    }

    pub fn describe_at(
        &self,
        model: &SemanticModel,
        position: TextSize,
        value: i64,
    ) -> Option<String> {
        if !self.contains(value) {
            return None;
        }
        let table = self.runtime_name_at(model, position);
        let mut bits = value;
        let mut parts = Vec::new();
        // Prefer individual bits over aliases/composite members.
        for single in [true, false] {
            for flag in &self.members {
                let member = flag.value;
                if (member.count_ones() == 1) != single {
                    continue;
                }
                if flag.is_set(value) && (member == 0 || bits & member != 0) {
                    parts.push(match table {
                        Some(table) => flag.access(model, table),
                        None => flag.key.to_path(),
                    });
                    bits &= !member;
                }
                if bits == 0 && !parts.is_empty() {
                    return Some(parts.join(" | "));
                }
            }
        }
        if bits != 0 || parts.is_empty() {
            parts.push(bits.to_string());
        }
        Some(parts.join(" | "))
    }
}

impl SemanticModel<'_> {
    pub fn flag_enum(&self, ty: &LuaType) -> Option<Rc<FlagEnum>> {
        let (LuaType::Ref(id) | LuaType::Def(id) | LuaType::FlagConst(id, _)) = ty else {
            return None;
        };
        let def = self.type_def_of(id)?;
        if !def.flags.enum_flags {
            return None;
        }
        if let Some(value) = self.cache.borrow().flag_enums.get(&def.id) {
            return value.clone();
        }
        let result = self.read_flag_enum(&def).map(Rc::new);
        self.cache
            .borrow_mut()
            .flag_enums
            .insert(def.id, result.clone());
        result
    }

    /// AND can only clear bits, so choose the narrower mask. OR and XOR need
    /// a mask covering both operands. A constant only contributes its known bits.
    pub(crate) fn bitwise_flag_mask(
        &self,
        op: BinaryOperator,
        left: &LuaType,
        right: &LuaType,
    ) -> Option<Rc<FlagEnum>> {
        let a = self.display_flag_enum(left);
        let b = self.display_flag_enum(right);
        if op == BinaryOperator::OpBAnd {
            return match (a, b) {
                (Some(a), Some(b)) if a.id == b.id => Some(a),
                (Some(a), Some(b)) if a.mask != b.mask && a.contains(b.mask) => Some(b),
                (Some(a), Some(b)) if a.mask != b.mask && b.contains(a.mask) => Some(a),
                (Some(_), Some(_)) => None,
                (a, b) => a.or(b),
            };
        }
        let fits = |flags: &FlagEnum, value: &LuaType, other: Option<&FlagEnum>| {
            value
                .as_integral_value()
                .or_else(|| other.map(|f| f.mask))
                .is_some_and(|n| flags.contains(n))
        };
        let lhs = a.as_ref().filter(|f| fits(f, right, b.as_deref()));
        let rhs = b.as_ref().filter(|f| fits(f, left, a.as_deref()));
        match (lhs, rhs) {
            (Some(a), Some(b)) if a.id == b.id => Some(a.clone()),
            (Some(a), Some(b)) => match (left.as_integral_value(), right.as_integral_value()) {
                (None, Some(_)) => Some(a.clone()),
                (Some(_), None) => Some(b.clone()),
                _ if a.mask != b.mask && a.contains(b.mask) => Some(a.clone()),
                _ if a.mask != b.mask && b.contains(a.mask) => Some(b.clone()),
                _ => None,
            },
            _ => lhs.or(rhs).cloned(),
        }
    }

    pub(super) fn has_flag_branch(&self, ty: &LuaType) -> bool {
        match ty {
            LuaType::Union(union) => union.iter().any(|part| self.flag_enum(part).is_some()),
            _ => self.flag_enum(ty).is_some(),
        }
    }

    /// Resolve a single enum for display, accepting aliases and optional flags.
    /// Never pick one member of an ambiguous union to drive a source edit.
    pub fn display_flag_enum(&self, ty: &LuaType) -> Option<Rc<FlagEnum>> {
        if matches!(ty, LuaType::FlagConst(..)) {
            return self.flag_enum(ty);
        }
        if !matches!(
            ty,
            LuaType::Ref(_) | LuaType::Def(_) | LuaType::Union(_) | LuaType::Generic(_)
        ) {
            return None;
        }
        let ty = type_eval::expand_alias_branches(self, ty)?;
        if let LuaType::Union(union) = &ty {
            // Control-flow narrowing can leave a union of constants and
            // their original enum. Distinct flag enums remain ambiguous.
            let flags = union.iter().find_map(|part| self.flag_enum(part))?;
            for part in union.iter() {
                match part {
                    LuaType::Nil => {}
                    LuaType::IntegerConst(n) | LuaType::DocIntegerConst(n)
                        if flags.contains(*n) => {}
                    LuaType::Ref(id) | LuaType::Def(id) | LuaType::FlagConst(id, _)
                        if id == &flags.id => {}
                    _ => return None,
                }
            }
            return Some(flags);
        }
        self.flag_enum(&ty)
    }

    /// A literal has an integer type of its own. Recover its expected type
    /// from the exact argument, declaration, assignment, or enclosing field.
    pub fn flags_for_literal(&self, expr: &LuaExpr) -> Option<Rc<FlagEnum>> {
        let ty = self.expected_literal_type(expr, 0)?;
        self.display_flag_enum(&ty)
    }

    fn read_flag_enum(&self, def: &TypeDef) -> Option<FlagEnum> {
        let owner = self.enum_table_owner(def)?;
        let tree = self.syntax_tree_of(def.file_id)?;
        let root = tree.get_red_root();
        let mut members = Vec::new();
        let mut mask = 0;
        let mut known_keys = true;
        let mut keys = HashSet::new();
        let table = owner.member_key_range()?;
        let fields = LuaTableExpr::cast(root.covering_element(table).into_node()?)?;
        let facts = self.file_facts_of(def.file_id)?;
        for field in fields.get_fields() {
            let expr = field.get_value_expr()?;
            let value = self.constant_integer(&expr)?;
            // A malformed `[key] =` can expose the key as the last expression.
            if field.is_assign_field()
                && field.token_by_kind(LuaTokenKind::TkAssign)?.get_position()
                    >= expr.get_position()
            {
                return None;
            }
            let (key, id) = if let Some(key_expr) = field.child::<LuaExpr>()
                && key_expr.get_range() != expr.get_range()
            {
                // Computed keys are display labels until the expression has
                // been resolved. Offer numeric values if a key is unknown.
                let key = self
                    .constant_member_key(key_expr.clone())
                    .unwrap_or_else(|| {
                        known_keys = false;
                        LuaMemberKey::Name(format!("[{}]", key_expr.syntax().text()).into())
                    });
                (key, SemanticId::member(def.file_id, key_expr.get_range()))
            } else {
                let member = facts.member_by_value_syntax(expr.get_syntax_id())?;
                (member.key.clone(), member.id.clone())
            };
            // Distinct aliases may share bits. A duplicate runtime key,
            // including [1 + 1] and [2], has no unambiguous editor value.
            if !keys.insert(key.clone()) {
                return None;
            }
            mask |= value;
            members.push(FlagMember { key, value, id });
        }
        // The enum table may be the second (or later) initializer. Only
        // suggest a runtime path when the matching target is unambiguous.
        let runtime_name = match LuaAst::cast(def.owner_syntax?.to_node_from_root(&root)?)? {
            _ if !known_keys => None,
            LuaAst::LuaLocalStat(local) if !def.is_type_only_flags() => local
                .get_value_exprs()
                .position(|value| value.get_range() == table)
                .and_then(|i| local.get_local_name_list().nth(i))
                .and_then(|name| name.get_name_token())
                .map(|token| token.get_name_text().to_string()),
            LuaAst::LuaAssignStat(assign) => {
                let (targets, values) = assign.get_var_and_expr_list();
                values
                    .iter()
                    .position(|value| value.get_range() == table)
                    .and_then(|i| targets.get(i))
                    .and_then(|target| {
                        // Access paths flatten calls and computed keys.
                        target
                            .get_access_path()
                            .filter(|path| target.syntax().text() == path.as_str())
                    })
            }
            _ => None,
        };
        let defined_at = def.owner_syntax?.get_range().end();
        let runtime_local = runtime_name.as_deref().and_then(|path| {
            self.file_facts_of(def.file_id)?
                .find_visible_decl_before_offset(path.split('.').next()?, defined_at)
                .filter(|decl| decl.kind.is_local())
                .map(|decl| decl.id.clone())
        });
        (!members.is_empty()).then(|| FlagEnum {
            id: def.type_decl_id(),
            name: def.full_name.to_string(),
            mask,
            members,
            runtime_name,
            runtime_local,
            defined_at,
            defined_in: def.file_id,
            stable_at_export: Default::default(),
        })
    }
}

#[cfg(test)]
mod tests;
