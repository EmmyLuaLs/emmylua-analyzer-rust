//! # Bytecode-style type inference VM
//!
//! Compile: expression tree -> linear bytecode (task-stack traversal, zero recursion).
//! Interpret: flat PC loop + value stack + `computing` cycle protection (LuaType has no
//! fixpoint domain, so cycle re-entry pushes Unknown).
//!
//! Values = `LuaType` + optional owner (for member lookup). Cross-file member/declaration
//! resolution is delegated to semantic queries.

use crate::semantic_db;
use crate::semantic_model;
use std::collections::HashSet;
use std::rc::Rc;

use emmylua_parser::{
    BinaryOperator, LuaAstNode, LuaCallExpr, LuaClosureExpr, LuaDocFuncType, LuaDocType, LuaExpr,
    LuaIndexKey, LuaReturnStat, LuaSyntaxId,
};

use hashbrown::HashMap;
use smol_str::SmolStr;

use crate::semantic_db::def::{
    ConstructorAttribute, ConstructorReturnMode, DeclKind, DocGenericParam, SemanticId, Signature,
    SignatureDoc,
};
use crate::semantic_db::types::PrimitiveType;
use crate::semantic_model::doc_types::DocTypeScope;
use crate::semantic_model::flow::{ExprCastMode, type_of_expr_with_cast};
use crate::semantic_model::member::{
    MemberInfo, metatable_type, table_const_class_type, table_metatable_index_info,
};
use crate::semantic_model::type_eval::{
    class_generic_map, eval_conditionals, expand_alias_generic, expand_alias_head,
    sanitize_unresolved_generics, sanitize_unresolved_generics_with_model, substitute_named_refs,
};
use crate::{
    AsyncState, FileId, GenericTpl, GenericTplId, InFiled, LuaAliasCallKind, LuaArrayType,
    LuaFunctionType, LuaGenericType, LuaMemberKey, LuaObjectType, LuaTupleStatus, LuaTupleType,
    LuaType, LuaTypeDeclId, LuaTypeNode, TypeDef, TypeDefKind, TypeScope, VariadicType,
};

use super::callable::CallableCandidateSet;
use super::overload::{
    CallArg, call_operator_self_type, match_call_candidate, pcall_callback_ret, pcall_return_type,
    select_callable, select_callable_partial,
};
use super::unify;
use crate::semantic_model::SemanticModel;
use crate::{
    LuaAliasCallType, LuaConditionalType, LuaInstanceType, LuaIntersectionType, LuaMappedType,
    LuaMultiLineUnion,
};

/// Signatures from one function definition, before candidate ordering or flow filtering.
pub(crate) struct SignatureProjection {
    pub(crate) main: Option<LuaFunctionType>,
    pub(crate) overloads: Vec<LuaFunctionType>,
}

/// The operand determines both the index metadata and the stack shape.
#[derive(Debug, Clone)]
pub enum IndexKey {
    Static(LuaMemberKey),
    Dynamic(LuaSyntaxId),
}

#[derive(Debug, Clone)]
pub enum Instr {
    /// Literal primitive.
    PushPrimitive(PrimitiveType),
    /// Concrete value type (string constants / anonymous table identity etc.).
    PushValue(LuaType),
    PushUnknown,
    /// Reduce a multiple-value expression to its first value (nil when empty).
    AdjustToOne,
    /// Closure reference (marks syntax for Call to back-infer params).
    PushClosure {
        syntax: LuaSyntaxId,
    },
    /// Name reference -> (owner, type).
    LoadName {
        name: String,
        offset: rowan::TextSize,
    },
    /// Pop owner (and dynamic key, if any), then push the member value.
    IndexMember(IndexKey, LuaSyntaxId),
    /// Pop callee + n args -> call inference (unify and substitute return).
    Call {
        arg_count: usize,
        colon_call: bool,
        generic_type_syntaxes: Vec<LuaSyntaxId>,
        arg_syntaxes: Vec<LuaSyntaxId>,
    },
    /// Unary operation (unm/len, including operator overload): pop operand -> result.
    UnaryOp {
        op: emmylua_parser::UnaryOperator,
    },
    /// Binary operation: pop two -> result.
    Binary {
        op: BinaryOperator,
        /// Left expression syntax (short-circuit evaluation needs nullable-member awareness).
        left_syntax: Option<LuaSyntaxId>,
        /// Right expression syntax (kept for future extension).
        right_syntax: Option<LuaSyntaxId>,
    },
    /// Top of stack is the result.
    Result,
}

// ──────────────────────────────────────────────
// Values
// ──────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Value {
    pub ty: LuaType,
    pub owner: Option<SemanticId>,
    pub closure_syntax: Option<LuaSyntaxId>,
    /// Receiver type before member access (used for method `self` substitution).
    pub receiver: Option<LuaType>,
}

impl Value {
    fn plain(ty: LuaType) -> Self {
        Self {
            ty,
            owner: None,
            closure_syntax: None,
            receiver: None,
        }
    }
}

enum CTask {
    Expr(LuaExpr),
    AdjustToOne,
    Index(IndexKey, LuaSyntaxId),
    Call {
        arg_count: usize,
        colon_call: bool,
        generic_type_syntaxes: Vec<LuaSyntaxId>,
        arg_syntaxes: Vec<LuaSyntaxId>,
    },
    /// Unary operation (unm/len): compile the operand first, then emit a UnaryOp instruction.
    UnaryOp {
        op: emmylua_parser::UnaryOperator,
    },
    /// Binary operation: compile `right` first, then emit a Binary instruction.
    BinaryR {
        op: BinaryOperator,
        right: LuaExpr,
        left_syntax: Option<LuaSyntaxId>,
    },
    EmitBinary {
        op: BinaryOperator,
        left_syntax: Option<LuaSyntaxId>,
        right_syntax: Option<LuaSyntaxId>,
    },
}

/// Compile an expression -> linear bytecode.
pub fn compile(expr: LuaExpr, file_id: FileId, out: &mut Vec<Instr>) {
    let mut stack = vec![CTask::Expr(expr)];
    while let Some(task) = stack.pop() {
        match task {
            CTask::Expr(expr) => compile_expr(&expr, file_id, out, &mut stack),
            CTask::AdjustToOne => out.push(Instr::AdjustToOne),
            CTask::Index(key, site) => out.push(Instr::IndexMember(key, site)),
            CTask::Call {
                arg_count,
                colon_call,
                generic_type_syntaxes,
                arg_syntaxes,
            } => out.push(Instr::Call {
                arg_count,
                colon_call,
                generic_type_syntaxes,
                arg_syntaxes,
            }),
            CTask::UnaryOp { op } => out.push(Instr::UnaryOp { op }),
            CTask::BinaryR {
                op,
                right,
                left_syntax,
            } => {
                // Order: compile `right` first (left is already at the bottom of the value
                // stack), then emit Binary.
                stack.push(CTask::EmitBinary {
                    op,
                    left_syntax,
                    right_syntax: Some(right.get_syntax_id()),
                });
                stack.push(CTask::Expr(right));
            }
            CTask::EmitBinary {
                op,
                left_syntax,
                right_syntax,
            } => out.push(Instr::Binary {
                op,
                left_syntax,
                right_syntax,
            }),
        }
    }
}

fn index_key_to_member_key(key: &LuaIndexKey) -> Option<LuaMemberKey> {
    match key {
        LuaIndexKey::Name(name) => Some(LuaMemberKey::Name(SmolStr::new(name.get_name_text()))),
        LuaIndexKey::String(s) => Some(LuaMemberKey::Name(SmolStr::new(s.get_value()))),
        LuaIndexKey::Integer(i) => match i.get_number_value() {
            emmylua_parser::NumberResult::Int(n) => Some(LuaMemberKey::Integer(n)),
            emmylua_parser::NumberResult::Uint(n) => Some(LuaMemberKey::Integer(n as i64)),
            _ => None,
        },
        LuaIndexKey::Idx(i) => Some(LuaMemberKey::Integer(*i as i64)),
        LuaIndexKey::Expr(_) => None,
    }
}

fn compile_expr(expr: &LuaExpr, file_id: FileId, out: &mut Vec<Instr>, stack: &mut Vec<CTask>) {
    match expr {
        LuaExpr::LiteralExpr(literal) => {
            match literal.get_literal() {
                // String literal -> StringConst (require module names / member keys consume
                // constant info).
                Some(emmylua_parser::LuaLiteralToken::String(str)) => {
                    out.push(Instr::PushValue(LuaType::StringConst(
                        SmolStr::new(str.get_value()).into(),
                    )));
                }
                Some(emmylua_parser::LuaLiteralToken::Number(number)) => {
                    match number.get_number_value() {
                        emmylua_parser::NumberResult::Int(i) => {
                            out.push(Instr::PushValue(LuaType::IntegerConst(i)));
                        }
                        emmylua_parser::NumberResult::Uint(u) => {
                            out.push(Instr::PushValue(LuaType::IntegerConst(u as i64)));
                        }
                        emmylua_parser::NumberResult::Float(f) => {
                            out.push(Instr::PushValue(LuaType::FloatConst(f)));
                        }
                        emmylua_parser::NumberResult::Number => {
                            out.push(Instr::PushPrimitive(PrimitiveType::Number));
                        }
                    }
                }
                Some(emmylua_parser::LuaLiteralToken::Bool(bool)) => {
                    // Boolean literal -> BooleanConst (is_always_truthy/falsy predicates
                    // consume const info).
                    out.push(Instr::PushValue(LuaType::BooleanConst(bool.is_true())));
                }
                Some(emmylua_parser::LuaLiteralToken::Nil(_)) => {
                    out.push(Instr::PushPrimitive(PrimitiveType::Nil));
                }
                Some(emmylua_parser::LuaLiteralToken::Dots(_)) => {
                    // Variadic args `...`: load by name and let `load_name` resolve the
                    // enclosing closure's variadic type.
                    out.push(Instr::LoadName {
                        name: "...".to_string(),
                        offset: literal.syntax().text_range().start(),
                    });
                }
                _ => {
                    out.push(Instr::PushUnknown);
                }
            };
        }
        LuaExpr::NameExpr(name_expr) => {
            if let Some(name) = name_expr.get_name_text() {
                out.push(Instr::LoadName {
                    name: name.to_string(),
                    offset: name_expr.get_position(),
                });
            } else {
                out.push(Instr::PushUnknown);
            }
        }
        LuaExpr::IndexExpr(index_expr) => {
            stack.push(CTask::AdjustToOne);
            let index_key = index_expr.get_index_key();
            let key = index_key.as_ref().and_then(index_key_to_member_key);
            if let Some(prefix) = index_expr.get_prefix_expr() {
                if let Some(LuaIndexKey::Expr(key_expr)) = index_key {
                    // Dynamic key: prefix, key, IndexMember(dynamic).
                    stack.push(CTask::Index(
                        IndexKey::Dynamic(key_expr.get_syntax_id()),
                        index_expr.get_syntax_id(),
                    ));
                    stack.push(CTask::Expr(key_expr));
                    stack.push(CTask::Expr(prefix));
                } else {
                    // Preserve the unknown-member fallback for incomplete Lua syntax.
                    let key = key.unwrap_or_else(|| LuaMemberKey::Name(SmolStr::new("")));
                    stack.push(CTask::Index(
                        IndexKey::Static(key),
                        index_expr.get_syntax_id(),
                    ));
                    stack.push(CTask::Expr(prefix));
                }
            } else {
                out.push(Instr::PushUnknown);
            }
        }
        LuaExpr::CallExpr(call_expr) => {
            let arg_count = call_expr.get_args_count().unwrap_or(0);
            let mut args = Vec::new();
            if let Some(arg_list) = call_expr.get_args_list() {
                args = arg_list.get_args().collect();
            }
            if let Some(prefix) = call_expr.get_prefix_expr() {
                let generic_type_syntaxes = call_expr
                    .get_call_generic_type_list()
                    .map(|list| {
                        list.get_types()
                            .map(|ty| ty.get_syntax_id())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let arg_syntaxes: Vec<LuaSyntaxId> = call_expr
                    .get_args_list()
                    .map(|list| list.get_args().map(|arg| arg.get_syntax_id()).collect())
                    .unwrap_or_default();
                stack.push(CTask::Call {
                    arg_count,
                    colon_call: call_expr.is_colon_call(),
                    generic_type_syntaxes,
                    arg_syntaxes,
                });
                for arg in args.into_iter().rev() {
                    stack.push(CTask::Expr(arg));
                }
                stack.push(CTask::Expr(prefix));
            } else {
                out.push(Instr::PushUnknown);
            }
        }
        LuaExpr::BinaryExpr(binary) => {
            if let (Some(op), Some((left, right))) = (
                binary.get_op_token().map(|t| t.get_op()),
                binary.get_exprs(),
            ) {
                stack.push(CTask::BinaryR {
                    op,
                    right,
                    left_syntax: Some(left.get_syntax_id()),
                });
                stack.push(CTask::Expr(left));
            } else {
                out.push(Instr::PushUnknown);
            }
        }
        LuaExpr::ClosureExpr(closure) => {
            out.push(Instr::PushClosure {
                syntax: closure.get_syntax_id(),
            });
        }
        LuaExpr::ParenExpr(paren) => {
            if let Some(inner) = paren.get_expr() {
                stack.push(CTask::AdjustToOne);
                stack.push(CTask::Expr(inner));
            } else {
                out.push(Instr::PushUnknown);
            }
        }
        // Anonymous table literal: TableConst preserves synthetic identity
        // ((file, range) -> member lookup).
        LuaExpr::TableExpr(table) => out.push(Instr::PushValue(LuaType::TableConst(InFiled::new(
            file_id,
            table.get_range(),
        )))),
        LuaExpr::UnaryExpr(unary) => {
            // M0: `not` -> Boolean; `-x`/`#x` -> operator overload (`---@operator unm/len`),
            // falling back to the operand type when no overload exists.
            let op = unary.get_op_token().map(|t| t.get_op());
            if op == Some(emmylua_parser::UnaryOperator::OpNot) {
                out.push(Instr::PushPrimitive(PrimitiveType::Boolean));
            } else if let Some(inner) = unary.get_expr() {
                stack.push(CTask::UnaryOp {
                    op: op.unwrap_or(emmylua_parser::UnaryOperator::OpUnm),
                });
                stack.push(CTask::Expr(inner));
            } else {
                out.push(Instr::PushUnknown);
            }
        }
        _ => out.push(Instr::PushUnknown),
    }
}

// ──────────────────────────────────────────────
// Interpreter (flat PC loop)
// ──────────────────────────────────────────────

/// Expand a type into callable candidates, including aliases, unions,
/// class `---@overload` and `---@operator call`.
pub(crate) fn expand_callable_types_in_model(
    model: &SemanticModel<'_>,
    ty: &LuaType,
) -> Vec<LuaFunctionType> {
    let vm = InferVm::new(model, &[]);
    let mut visited = Vec::new();
    vm.expand_callable_types(ty, &mut visited)
}

pub struct InferVm<'a> {
    model: &'a SemanticModel<'a>,
    code: &'a [Instr],
    pc: usize,
    stack: Vec<Value>,
    /// Cycle guard: declarations/members currently being computed.
    computing: HashSet<SemanticId>,
    /// Closure parameter environment (filled by Call, read by LoadName for Params).
    pub closure_params: HashMap<(LuaSyntaxId, usize), LuaType>,
    /// Recursion depth for callback-call back-inference (prevents infinite expansion of
    /// self-referential calls like `wrap(wrap, ...)`).
    callback_call_depth: usize,
}

impl<'a> InferVm<'a> {
    pub fn new(model: &'a SemanticModel<'a>, code: &'a [Instr]) -> Self {
        Self {
            model,
            code,
            pc: 0,
            stack: Vec::new(),
            computing: HashSet::new(),
            closure_params: HashMap::new(),
            callback_call_depth: 0,
        }
    }

    pub fn run(&mut self) -> LuaType {
        while self.pc < self.code.len() {
            let instr = self.code[self.pc].clone();
            self.pc += 1;
            match instr {
                Instr::Result => break,
                instr => self.execute(instr),
            }
        }
        self.stack
            .last()
            .map(|value| value.ty.clone())
            .unwrap_or(LuaType::Unknown)
    }

    /// Evaluate a sub-expression in a child VM that inherits the current cyclone
    /// state (`computing` member IDs and closure parameter environment).
    ///
    /// This prevents `InferVm -> SemanticModel::type_of_expr -> new InferVm` from
    /// losing the in-progress member/decl guards and restarting unbounded recursion.
    fn type_of_expr_inherit(&self, expr_syntax: LuaSyntaxId) -> LuaType {
        let Some(tree) = self.model.syntax_tree() else {
            return LuaType::Unknown;
        };
        let root = tree.get_red_root();
        let Some(node) = expr_syntax.to_node_from_root(&root) else {
            return LuaType::Unknown;
        };
        let Some(expr) = LuaExpr::cast(node) else {
            return LuaType::Unknown;
        };
        let mut code = Vec::new();
        compile(expr, self.model.file_id(), &mut code);
        code.push(Instr::Result);
        let mut vm = InferVm::new(self.model, &code);
        vm.computing = self.computing.clone();
        vm.closure_params = self.closure_params.clone();
        vm.callback_call_depth = self.callback_call_depth;
        vm.run()
    }

    fn execute(&mut self, instr: Instr) {
        match instr {
            Instr::PushPrimitive(p) => {
                let ty = primitive_lua_type(p);
                self.stack.push(Value::plain(ty));
            }
            Instr::PushValue(ty) => self.stack.push(Value::plain(ty)),
            Instr::PushUnknown => self.stack.push(Value::plain(LuaType::Unknown)),
            Instr::AdjustToOne => {
                if let Some(value) = self.stack.last_mut() {
                    value.ty = value.ty.get_result_slot_type(0).unwrap_or(LuaType::Nil);
                }
            }
            Instr::PushClosure { syntax } => self.stack.push(Value {
                ty: LuaType::Function,
                owner: None,
                closure_syntax: Some(syntax),
                receiver: None,
            }),
            Instr::LoadName { name, offset } => {
                let value = self.load_name(&name, offset);
                self.stack.push(value);
            }
            Instr::IndexMember(IndexKey::Dynamic(syntax), site) => {
                debug_assert!(
                    self.stack.len() >= 2,
                    "dynamic index needs an owner and key"
                );
                let mut key_value = self.stack.pop().unwrap_or(Value::plain(LuaType::Unknown));
                let owner_value = self.stack.pop().unwrap_or(Value::plain(LuaType::Unknown));
                // Query the key subtree, not the enclosing index. Results are cached
                // by syntax/offset; ordinary inference also guards dependency cycles.
                let flow_ty = self
                    .model
                    .type_of_expr_at(syntax, syntax.get_range().start());
                // Nil and Never can be valid narrowing results, not inference failures.
                // Casts can also widen types, so a subtype-only replacement is incorrect.
                if !matches!(flow_ty, LuaType::Unknown | LuaType::Any) {
                    key_value.ty = flow_ty;
                }
                key_value.ty = key_value.ty.get_result_slot_type(0).unwrap_or(LuaType::Nil);
                let value = self.index_member_dynamic(owner_value, key_value);
                self.push_indexed_value(value, site);
            }
            Instr::IndexMember(IndexKey::Static(key), site) => {
                debug_assert!(!self.stack.is_empty(), "static index needs an owner");
                let owner_value = self.stack.pop().unwrap_or(Value::plain(LuaType::Unknown));
                if let LuaMemberKey::Integer(_) = &key
                    && let LuaType::Array(array) = &owner_value.ty
                {
                    let base = array.get_base().clone();
                    let ty = if self.model.strict_array_index() {
                        LuaType::from_vec(vec![base, LuaType::Nil])
                    } else {
                        base
                    };
                    self.stack.push(Value::plain(ty));
                } else {
                    let value = self.index_member(owner_value, &key);
                    self.push_indexed_value(value, site);
                }
            }
            Instr::Call {
                arg_count,
                colon_call,
                generic_type_syntaxes,
                arg_syntaxes,
            } => {
                // Pop args first (collect in reverse -> reverse), then pop callee (pushed first).
                let mut args: Vec<Value> =
                    (0..arg_count).filter_map(|_| self.stack.pop()).collect();
                args.reverse();
                // Inline `--[[@as T]]` and other flow casts are attached to arg expression
                // nodes; use flow-sensitive expression types to override bare VM types so
                // generic calls can back-infer from the cast type.
                let arg_count = args.len();
                for (index, arg) in args.iter_mut().enumerate() {
                    if let Some(syntax) = arg_syntaxes.get(index) {
                        let flow_ty = self
                            .model
                            .type_of_expr_at(*syntax, syntax.get_range().start());
                        if flow_ty != arg.ty && !matches!(flow_ty, LuaType::Unknown | LuaType::Any)
                        {
                            arg.ty = flow_ty;
                        }
                    }
                    // Only the last argument can supply multiple values.
                    if index + 1 < arg_count {
                        arg.ty = arg.ty.get_result_slot_type(0).unwrap_or(LuaType::Nil);
                    }
                }
                let callee = self.stack.pop().unwrap_or(Value::plain(LuaType::Unknown));
                let value = self.call(callee, &args, colon_call, &generic_type_syntaxes);
                self.stack.push(value);
            }
            Instr::UnaryOp { op } => {
                let operand = self.stack.pop().unwrap_or(Value::plain(LuaType::Unknown));
                let operand_ty = operand.ty.get_result_slot_type(0).unwrap_or(LuaType::Nil);
                let ty = unary_type(self.model, op, &operand_ty);
                self.stack.push(Value::plain(ty));
            }
            Instr::Binary {
                op,
                left_syntax,
                right_syntax,
            } => {
                let mut right = self.stack.pop().unwrap_or(Value::plain(LuaType::Unknown));
                let mut left = self.stack.pop().unwrap_or(Value::plain(LuaType::Unknown));
                left.ty = left.ty.get_result_slot_type(0).unwrap_or(LuaType::Nil);
                right.ty = right.ty.get_result_slot_type(0).unwrap_or(LuaType::Nil);
                if matches!(op, BinaryOperator::OpAnd | BinaryOperator::OpOr) {
                    if let Some(left_syntax) = left_syntax {
                        if let Some(nullable_extra) =
                            logical_left_nullable_extra(self.model, left_syntax)
                        {
                            left.ty = merge(left.ty.clone(), nullable_extra);
                        }
                    }
                    if let Some(right_syntax) = right_syntax {
                        if let Some(nullable_extra) =
                            logical_left_nullable_extra(self.model, right_syntax)
                        {
                            right.ty = merge(right.ty.clone(), nullable_extra);
                        }
                    }
                }
                let ty = binary_type(
                    self.model,
                    op,
                    &left.ty,
                    &right.ty,
                    left_syntax.zip(right_syntax),
                );
                self.stack.push(Value::plain(ty));
            }
            Instr::Result => {}
        }
    }

    fn load_name(&mut self, name: &str, offset: rowan::TextSize) -> Value {
        // A vararg use carries the whole sequence, even though it resolves to a parameter.
        if name == "..." {
            return Value::plain(self.enclosing_variadic_type(offset).unwrap_or_else(|| {
                LuaType::Variadic(Rc::new(VariadicType::Repeat(LuaType::Unknown)))
            }));
        }
        // Local declaration.
        if let Some(decl) = self.model.resolve_name(offset) {
            // Closure param: look up the environment.
            if let Some(closure_params) = self.enclosing_closure_params_for_decl(&decl) {
                return Value::plain(closure_params);
            }
            if self.computing.contains(&decl) {
                return Value::plain(LuaType::Unknown);
            }
            self.computing.insert(decl.clone());
            let mut ty = self.model.type_of_decl_at(&decl, offset);
            self.computing.remove(&decl);
            // Lua semantics: an uninitialized local reads as nil in an expression. Use nil
            // only when no declaration/flow type can provide information; do not change
            // iteration variables, `---@type`, module/class-associated declarations, etc.
            if matches!(ty, LuaType::Unknown)
                && let Some(facts) = self.model.file_facts()
                && let Some(info) = facts.decl_by_id(&decl)
                && matches!(info.kind, DeclKind::Local { is_iter: false, .. })
                && info.value_expr_syntax.is_none()
                && info.doc_type_syntax.is_none()
                && info.module_path.is_none()
                && !info.owner_syntax.is_some_and(|owner| {
                    facts
                        .type_defs
                        .iter()
                        .any(|def| def.owner_syntax == Some(owner))
                })
            {
                ty = LuaType::Nil;
            }
            return Value {
                ty,
                owner: Some(decl),
                closure_syntax: None,
                receiver: None,
            };
        }
        // Implicit `self` in method definitions: take the owner type of the member that
        // owns the enclosing closure.
        if name == "self"
            && let Some(value) = self.method_self_value(offset)
        {
            return value;
        }
        // Global name.
        let owner = SemanticId::name(SmolStr::new(name));
        let ty = self.global_type(&owner);
        Value {
            ty,
            owner: Some(owner),
            closure_syntax: None,
            receiver: None,
        }
    }

    /// Innermost closure containing `offset`, found by walking token ancestors
    /// instead of scanning every closure in the file.
    fn enclosing_closure_at(&self, offset: rowan::TextSize) -> Option<LuaClosureExpr> {
        self.model.enclosing_closure_at(offset)
    }

    /// Implicit `self` type in method definitions: find the innermost closure containing
    /// `offset`, then use `member.value_syntax` to look up which owner this method belongs
    /// to and take that owner's type.
    fn method_self_value(&self, offset: rowan::TextSize) -> Option<Value> {
        let closure = self.enclosing_closure_at(offset)?;
        let closure_syntax = closure.get_syntax_id();
        let facts = self.model.file_facts()?;
        let member = facts.member_by_value_syntax(closure_syntax)?;
        let owner = member.owner.clone();

        let (owner_ty, owner_value) = match &owner {
            SemanticId::Decl(decl) => (
                self.model.type_of_decl(&SemanticId::Decl(decl.clone()))?,
                owner.clone(),
            ),
            SemanticId::TypeDef(def) => {
                let id = match &def.scope {
                    TypeScope::Global => LuaTypeDeclId::global(&def.full_name),
                    TypeScope::Internal(workspace_id) => {
                        LuaTypeDeclId::internal(*workspace_id, &def.full_name)
                    }
                    TypeScope::File(file_id) => LuaTypeDeclId::file(*file_id, &def.full_name),
                };
                let def = self.model.type_def_of(&id)?;
                (self.model.type_def_ref(&def), owner.clone())
            }
            SemanticId::Name(name) => {
                let resolved = self.model.resolve_owner(&SemanticId::Name(name.clone()))?;
                let ty = match &resolved {
                    SemanticId::Decl(decl) => {
                        self.model.type_of_decl(&SemanticId::Decl(decl.clone()))?
                    }
                    SemanticId::TypeDef(def) => {
                        let id = match &def.scope {
                            TypeScope::Global => LuaTypeDeclId::global(&def.full_name),
                            TypeScope::Internal(workspace_id) => {
                                LuaTypeDeclId::internal(*workspace_id, &def.full_name)
                            }
                            TypeScope::File(file_id) => {
                                LuaTypeDeclId::file(*file_id, &def.full_name)
                            }
                        };
                        let def = self.model.type_def_of(&id)?;
                        self.model.type_def_ref(&def)
                    }
                    _ => return None,
                };
                (ty, resolved)
            }
            _ => return None,
        };

        // Consistent with `method_self_return_shell`: if the method owner is a runtime
        // declaration carrying a `---@class/@enum` type definition (same owner_syntax),
        // `self` takes that type definition instead of the bare table literal.
        let (owner_ty, owner_value) = if let SemanticId::Decl(decl_id) = &owner_value {
            let mut resolved = (owner_ty, owner_value.clone());
            if let Some(facts) = self.model.file_facts_of(decl_id.file_id)
                && let Some(decl) = facts.decl_by_id(&SemanticId::Decl(decl_id.clone()))
                && let Some(def) = facts
                    .type_defs
                    .iter()
                    .find(|def| def.owner_syntax.is_some() && def.owner_syntax == decl.owner_syntax)
            {
                resolved = (self.model.type_def_ref(def), def.id.clone());
            }
            resolved
        } else {
            (owner_ty, owner_value)
        };

        Some(Value {
            ty: owner_ty,
            owner: Some(owner_value),
            closure_syntax: None,
            receiver: None,
        })
    }

    /// Find the enclosing closure's variadic arg type for `offset` (`...`).
    fn enclosing_variadic_type(&self, offset: rowan::TextSize) -> Option<LuaType> {
        let closure = self.enclosing_closure_at(offset)?;
        let closure_syntax = closure.get_syntax_id();
        let fun = self.model.type_of_signature(closure_syntax)?;
        for (name, ty) in fun.get_params() {
            if name == "..." {
                let base = ty.clone().unwrap_or(LuaType::Unknown);
                return Some(match base {
                    // A declared `T...` expands tuple slots; a plain `T` repeats whole values.
                    LuaType::Variadic(_) => self.expand_unpack_return(base),
                    _ => LuaType::Variadic(Rc::new(VariadicType::Repeat(base))),
                });
            }
        }
        None
    }

    /// If `decl` is a closure param and that closure is in the environment, infer its type.
    /// If the environment is not filled yet, compile the wrapping call in place to
    /// back-infer (without recursing into the closure body, which is safe).
    fn enclosing_closure_params_for_decl(&mut self, decl: &SemanticId) -> Option<LuaType> {
        // Find decl's declaration -> if it is a Param, locate its closure and param index.
        let facts = self.model.file_facts()?;
        let decl = facts.decl_by_id(decl)?;
        if !matches!(decl.kind, DeclKind::Param) {
            return None;
        }
        let (signature, index) = facts.signature_and_param_index_of_decl(decl)?;
        let closure_syntax = signature.closure_syntax;
        if let Some(bound) = self.closure_params.get(&(closure_syntax, index)) {
            return Some(bound.clone());
        }
        // Environment not filled -> compile the wrapping call and back-infer arg types.
        let bound = closure_param_in(self.model, closure_syntax, index, self.computing.clone());
        if !matches!(bound, LuaType::Unknown) {
            self.closure_params
                .insert((closure_syntax, index), bound.clone());
            return Some(bound);
        }
        None
    }

    fn global_type(&self, owner: &SemanticId) -> LuaType {
        match self.model.resolve_owner(owner) {
            Some(SemanticId::Decl(decl)) => {
                let decl_id = SemanticId::Decl(decl);
                self.model
                    .type_of_decl(&decl_id)
                    .unwrap_or(LuaType::Unknown)
            }
            Some(SemanticId::TypeDef(def)) => {
                LuaType::Ref(LuaTypeDeclId::global(def.full_name.as_str()))
            }
            _ => LuaType::Unknown,
        }
    }

    /// Whether the file belongs to the STD workspace.
    fn is_std_file(model: &SemanticModel<'_>, file_id: FileId) -> bool {
        model.is_std_file(file_id)
    }

    fn index_member_dynamic(&mut self, owner: Value, key: Value) -> Value {
        match &key.ty {
            LuaType::StringConst(s) | LuaType::DocStringConst(s) => {
                self.index_member(owner, &LuaMemberKey::Name(SmolStr::new(s.as_str())))
            }
            LuaType::IntegerConst(i) | LuaType::DocIntegerConst(i) | LuaType::FlagConst(_, i) => {
                if let LuaType::Array(array) = &owner.ty {
                    let base = array.get_base().clone();
                    return Value::plain(if self.model.strict_array_index() {
                        LuaType::from_vec(vec![base, LuaType::Nil])
                    } else {
                        base
                    });
                }
                self.index_member(owner, &LuaMemberKey::Integer(*i))
            }
            LuaType::Union(union) => {
                let mut types = Vec::new();
                let mut any_string = false;
                let mut any_numeric = false;
                for component in union.iter() {
                    match component {
                        LuaType::StringConst(s) | LuaType::DocStringConst(s) => {
                            any_string = true;
                            let value = self.index_member(
                                owner.clone(),
                                &LuaMemberKey::Name(SmolStr::new(s.as_str())),
                            );
                            if !matches!(value.ty, LuaType::Unknown) {
                                if !types.contains(&value.ty) {
                                    types.push(value.ty);
                                }
                            }
                        }
                        LuaType::IntegerConst(i)
                        | LuaType::DocIntegerConst(i)
                        | LuaType::FlagConst(_, i) => {
                            any_numeric = true;
                            let value =
                                self.index_member(owner.clone(), &LuaMemberKey::Integer(*i));
                            if !matches!(value.ty, LuaType::Unknown) && !types.contains(&value.ty) {
                                types.push(value.ty);
                            }
                        }
                        LuaType::Number | LuaType::Integer | LuaType::FloatConst(_) => {
                            any_numeric = true;
                        }
                        LuaType::Nil => {}
                        _ => return Value::plain(LuaType::Unknown),
                    }
                }
                if let LuaType::Array(array) = &owner.ty {
                    if any_numeric
                        && !types
                            .iter()
                            .any(|ty| matches!(ty, LuaType::Nil) || ty == array.get_base())
                    {
                        types.push(array.get_base().clone());
                        if self.model.strict_array_index() {
                            types.push(LuaType::Nil);
                        }
                    }
                }
                if any_string && !types.is_empty() {
                    return Value::plain(LuaType::from_vec(types));
                }
                if any_numeric && !types.is_empty() {
                    return Value::plain(LuaType::from_vec(types));
                }
                Value::plain(LuaType::Unknown)
            }
            LuaType::Ref(_) | LuaType::Def(_) => {
                if self.model.flag_enum(&key.ty).is_some() {
                    return self.index_member_dynamic(owner, Value::plain(LuaType::Integer));
                }
                if is_enum_like_dynamic_key(self.model, &key.ty) {
                    // Enum member used as a key: resolve owner fields by each enum member name.
                    let Some(def) = self.model.type_def_of(match &key.ty {
                        LuaType::Ref(id) | LuaType::Def(id) => id,
                        _ => return Value::plain(LuaType::Unknown),
                    }) else {
                        return Value::plain(LuaType::Unknown);
                    };
                    let Some(enum_owner) = self.model.enum_table_owner(&def) else {
                        return Value::plain(LuaType::Unknown);
                    };
                    let mut types = Vec::new();
                    for member in self.model.members_of_owner(&enum_owner).iter() {
                        let member_key = LuaMemberKey::Name(member.name.clone());
                        let value = self.index_member(owner.clone(), &member_key);
                        if !matches!(value.ty, LuaType::Unknown) && !types.contains(&value.ty) {
                            types.push(value.ty);
                        }
                    }
                    return if types.is_empty() {
                        Value::plain(LuaType::Unknown)
                    } else {
                        Value::plain(LuaType::from_vec(types))
                    };
                }
                if let Some(def) = self.model.type_def_of(match &key.ty {
                    LuaType::Ref(id) | LuaType::Def(id) => id,
                    _ => return Value::plain(LuaType::Unknown),
                }) && let Some(target) = self.model.alias_target(&def)
                {
                    return self.index_member_dynamic(owner, Value::plain(target));
                }
                Value::plain(LuaType::Unknown)
            }
            LuaType::String => self.index_member_dynamic_string(owner),
            LuaType::Number | LuaType::Integer | LuaType::FloatConst(_) => {
                if let LuaType::Array(array) = &owner.ty {
                    let base = array.get_base().clone();
                    return Value::plain(if self.model.strict_array_index() {
                        LuaType::from_vec(vec![base, LuaType::Nil])
                    } else {
                        base
                    });
                }
                // A missing stored key can be supplied by an __index function.
                if let LuaType::TableConst(table) = &owner.ty {
                    let mut types = Vec::new();
                    for info in self.model.member_infos(&owner.ty) {
                        if matches!(info.key, LuaMemberKey::Integer(_))
                            && !types.contains(&info.typ)
                        {
                            types.push(info.typ.clone());
                        }
                    }
                    types.push(self.table_missing_index_type(table));
                    return Value::plain(LuaType::from_vec(types));
                }
                if let LuaType::Union(union) = &owner.ty {
                    let mut types = Vec::new();
                    for component in union.iter() {
                        let component_owner = Value {
                            ty: component.clone(),
                            owner: owner.owner.clone(),
                            closure_syntax: None,
                            receiver: owner.receiver.clone(),
                        };
                        let result = self.index_member_dynamic(component_owner, key.clone());
                        if !matches!(result.ty, LuaType::Unknown) && !types.contains(&result.ty) {
                            types.push(result.ty);
                        }
                    }
                    return if types.is_empty() {
                        Value::plain(LuaType::Unknown)
                    } else {
                        Value::plain(LuaType::from_vec(types))
                    };
                }
                Value::plain(LuaType::Unknown)
            }
            _ => Value::plain(LuaType::Unknown),
        }
    }

    fn table_missing_index_type(&self, table: &InFiled<rowan::TextRange>) -> LuaType {
        let Some(info) = table_metatable_index_info(self.model, table) else {
            return LuaType::Nil;
        };
        let LuaType::DocFunction(fun) = &info.typ else {
            return LuaType::Nil;
        };
        let ret = fun
            .get_ret()
            .get_result_slot_type(0)
            .unwrap_or(LuaType::Nil);
        let ret = expand_alias_head(self.model, &ret)
            .unwrap_or_else(|| LuaType::from_vec(vec![LuaType::Unknown, LuaType::Nil]));
        // A forwarded generic can remain an unresolved name here. It cannot
        // prove that the missing key has a value.
        let unresolved = |ty: &LuaType| {
            matches!(ty, LuaType::Ref(id) | LuaType::Def(id)
                if self.model.type_def_of(id).is_none())
        };
        let may_be_missing = match &ret {
            LuaType::Union(union) => union.iter().any(unresolved),
            _ => unresolved(&ret),
        };
        if may_be_missing {
            LuaType::make_nullable(ret)
        } else {
            ret
        }
    }

    /// Dynamic string-key access on a table literal:
    /// with named fields, include the missing-key type; when there are
    /// only `[key]` computed keys (currently recorded as `Name("")`), return the index
    /// signature's value type without adding nil.
    fn index_member_dynamic_string(&mut self, owner: Value) -> Value {
        let LuaType::TableConst(table) = &owner.ty else {
            let ty = self
                .model
                .applicable_index_infos(&owner.ty, &LuaType::String)
                .ok()
                .filter(|infos| !infos.is_empty())
                .map(|infos| {
                    LuaType::from_vec(infos.into_iter().map(|info| info.value_type).collect())
                })
                .unwrap_or(LuaType::Unknown);
            return Value::plain(ty);
        };
        let infos = self.model.member_infos(&owner.ty);
        let mut named_types = Vec::new();
        let mut empty_key_types = Vec::new();
        for info in infos {
            let LuaMemberKey::Name(name) = &info.key else {
                continue;
            };
            if name.is_empty() {
                if !empty_key_types.contains(&info.typ) {
                    empty_key_types.push(info.typ.clone());
                }
            } else if !named_types.contains(&info.typ) {
                named_types.push(info.typ.clone());
            }
        }
        if !named_types.is_empty() {
            named_types.push(self.table_missing_index_type(table));
            return Value::plain(LuaType::from_vec(named_types));
        }
        if !empty_key_types.is_empty() {
            return Value::plain(LuaType::from_vec(empty_key_types));
        }
        Value::plain(self.table_missing_index_type(table))
    }

    /// Find a generic param's constraint type by name in the current file's signatures
    /// (`---@generic T: Base` -> `Base`).
    fn generic_constraint_by_name(&self, name: &str) -> Option<LuaType> {
        let facts = self.model.file_facts()?;
        for (_signature, param) in facts.generic_param_constraints(name) {
            let Some(constraint) = param.constraint else {
                continue;
            };
            return Some(
                self.model
                    .project_doc_type(self.model.file_id(), constraint, &[]),
            );
        }
        None
    }

    fn push_indexed_value(&mut self, mut value: Value, site: LuaSyntaxId) {
        // A folded mask must use the value at the read, not the definition.
        if matches!(value.ty, LuaType::FlagConst(..)) {
            value.ty = self.model.type_of_expr_at(site, site.get_range().start());
        }
        self.stack.push(value);
    }

    fn index_member(&mut self, owner: Value, key: &LuaMemberKey) -> Value {
        let mut value = self.index_member_impl(owner, key);
        // Member projection only substitutes arguments. Evaluate the result
        // here, where the expression consumes it, rather than during lookup.
        value.ty = expand_alias_generic(self.model, &value.ty);
        value.ty = eval_conditionals(self.model, &value.ty);
        value
    }

    fn index_member_impl(&mut self, mut owner: Value, key: &LuaMemberKey) -> Value {
        let receiver_ty = Some(owner.ty.clone());
        // On `any` (including alias cycles that converge to any), any field is still any.
        if owner.ty.is_any() {
            return Value::plain(LuaType::Any);
        }
        // Member access on generic param `T: Base`: use the constraint type as the
        // member-lookup owner.
        if let LuaType::TplRef(tpl) = &owner.ty
            && let Some(constraint) = tpl.get_constraint()
        {
            owner.ty = constraint.clone();
        } else if let LuaType::Ref(id) = &owner.ty
            && let Some(constraint) = self.generic_constraint_by_name(id.get_name())
        {
            owner.ty = constraint;
        }
        // Candidate owner identities: table identity (TableConst synthetic (file, range))
        // is preferred for nested-table field ownership; then the declaration owner
        // (`local t = {}; t.a = 5` members belong to the Decl).
        let mut owners: Vec<SemanticId> = Vec::new();
        if let LuaType::TableConst(table) = &owner.ty {
            owners.push(SemanticId::member(table.file_id, table.value));
        }
        if let Some(owner_id) = &owner.owner
            && !owners.contains(owner_id)
        {
            owners.push(owner_id.clone());
        }
        // Runtime members of global declarations are collected under the `Name(path)` key
        // (`math.min`); even when the declaration is associated with `---@class mathlib`,
        // the Name identity must be retained.
        if let Some(SemanticId::Decl(decl_key)) = &owner.owner
            && let Some(facts) = self.model.file_facts_of(decl_key.file_id)
            && let Some(decl) = facts.decl_by_id(&SemanticId::Decl(decl_key.clone()))
            && matches!(decl.kind, DeclKind::Global)
        {
            let name_owner = SemanticId::Name(decl.name.clone());
            if !owners.contains(&name_owner) {
                owners.push(name_owner);
            }
        }
        // `local x = {}` associated with `---@class MyClass`: also add the class def as a
        // member candidate so `@field` typed members (e.g. `unpack` overloads) are
        // reachable through the table identity. The runtime table and class name may differ;
        // only the annotation and declaration need to share the same owner_syntax.
        if let Some(SemanticId::Decl(decl_key)) = &owner.owner
            && let Some(facts) = self.model.file_facts_of(decl_key.file_id)
            && let Some(decl) = facts.decl_by_id(&SemanticId::Decl(decl_key.clone()))
            && let Some(owner_syntax) = decl.owner_syntax
            && let Some(def) = facts
                .type_def_by_owner_syntax(owner_syntax)
                .filter(|def| matches!(def.kind, TypeDefKind::Class | TypeDefKind::Enum))
        {
            let type_def_id = def.id.clone();
            if !owners.contains(&type_def_id) {
                owners.push(type_def_id);
            }
        }
        // When a global class table is written directly as
        // `function GlobalClass:method()`, the method owner is `Name("GlobalClass")`. Only
        // add it when accessing through the class table itself (same-named Decl/Name), to
        // avoid leaking class-table runtime fields into arbitrary instances
        // (`local other: Foo` should not see `Foo.extra`).
        if let LuaType::Ref(id) | LuaType::Def(id) = &owner.ty
            && let Some(def) = self.model.type_def_of(id)
            && let Some(owner_id) = &owner.owner
            && owner_is_class_table_name(self.model, owner_id, def.name.as_str())
        {
            let name_owner = SemanticId::name(def.name.clone());
            if !owners.contains(&name_owner) {
                owners.push(name_owner);
            }
        }
        // Declared named-type members take precedence over runtime members on the
        // table/instance: `b["field"]` for `local b: B = { field = 1 }` should use the
        // class `@field field integer`, not project the table literal `1` as `IntegerConst`.
        let type_has_member = matches!(
            &owner.ty,
            LuaType::Ref(_) | LuaType::Def(_) | LuaType::Generic(_)
        ) && self.model.member_type(&owner.ty, key).is_some();
        for owner_id in owners {
            if type_has_member {
                continue;
            }
            // Cross-file member association. Several declarations may share one key
            // (version-gated stdlib overloads); prefer the declaration visible in the
            // configured runtime version.
            //
            // An unversioned declaration is always visible, so it never reaches the
            // fallback. The fallback only runs when every candidate is version-gated
            // and hidden in this runtime; then the choice follows member-index order
            // (workspace/discovery order) and keeps a type so the call still reports
            // Unknown instead of dropping the member entirely.
            let members = self.model.members_of_owner(&owner_id);
            let matching: Vec<_> = members
                .into_iter()
                .filter(|m| match key {
                    LuaMemberKey::Name(name) => &m.name == name,
                    LuaMemberKey::Integer(_) => self
                        .model
                        .file_facts_of(m.file_id)
                        .and_then(|facts| facts.member_by_id(&m.id))
                        .is_some_and(|member| &member.key == key),
                    _ => false,
                })
                .collect();
            let member = matching
                .iter()
                .find(|m| self.model.member_ref_versions_visible(m))
                .cloned()
                .or_else(|| matching.into_iter().next());
            if let Some(member) = member {
                if self.computing.contains(&member.id) {
                    return Value::plain(LuaType::Unknown);
                }
                self.computing.insert(member.id.clone());
                let mut ty = self
                    .model
                    .type_of_member(&member.id)
                    .unwrap_or(LuaType::Unknown);
                // For a table literal's computed key `[key] = 1` (currently recorded as
                // `Name("")`), preserve the literal type from construction in dynamic index;
                // named fields still go through the existing projection (`M.y = 1` stays Number).
                if matches!(&owner.ty, LuaType::TableConst(_))
                    && let Some(facts) = self.model.file_facts_of(member.file_id)
                    && let Some(member_def) = facts.member_by_id(&member.id)
                    && matches!(&member_def.key, LuaMemberKey::Name(name) if name.is_empty())
                    && let Some(value_syntax) = member_def.value_syntax
                {
                    let expr_ty = self.type_of_expr_inherit(value_syntax);
                    if !matches!(expr_ty, LuaType::Unknown) {
                        ty = expr_ty;
                    }
                }
                // When member-type projection fails, fall back to resolving by the prefix
                // type (common for stdlib global library members).
                if matches!(ty, LuaType::Unknown) {
                    let lua_key = key.clone();
                    if let Some(fallback) = self.model.member_type(&owner.ty, &lua_key) {
                        ty = fallback;
                    }
                }
                // If still a broad Function/Unknown, project a DocFunction from the member
                // closure expression.
                if matches!(ty, LuaType::Unknown | LuaType::Function)
                    && let Some(facts) = self.model.file_facts_of(member.file_id)
                    && let Some(member_def) = facts.member_by_id(&member.id)
                    && let Some(value_syntax) = member_def.value_syntax
                {
                    let expr_ty = self.type_of_expr_inherit(value_syntax);
                    if !matches!(expr_ty, LuaType::Unknown) {
                        ty = expr_ty;
                    }
                }
                self.computing.remove(&member.id);
                return Value {
                    ty,
                    owner: Some(member.id.clone()),
                    closure_syntax: None,
                    receiver: receiver_ty.clone(),
                };
            }
        }
        // Prefix-type member fallback: when no member is found under the owner syntax
        // identity, resolve by **type** (named type `@field` / inheritance chain / union
        // components, e.g. `t: T` with fields defined on T).
        let lua_key = key.clone();
        let member_type_fallback = self.model.member_type(&owner.ty, &lua_key);

        // Repeated `---@field event fun(...)` denotes overloads: multiple callable members
        // with the same key should be merged into a union so call inference can select a
        // candidate by args (a single member still keeps its original broad
        // Function/DocFunction projection).
        if let Some(overloaded_ty) = self.overloaded_callable_member_type(&owner.ty, &lua_key) {
            return Value {
                ty: overloaded_ty,
                owner: None,
                closure_syntax: None,
                receiver: receiver_ty.clone(),
            };
        }

        // When an exact type already exists, use it directly (preserves old behavior and
        // avoids breaking generic-constructor resolution). Stdlib globals/members need to
        // keep the Member owner for dispatch, so do not return early. The decision is based
        // on "declaration file belongs to the STD workspace", not a hardcoded name list.
        let is_std_global = matches!(&owner.owner, Some(SemanticId::Decl(key)) if {
            Self::is_std_file(self.model, key.file_id)
        });
        let needs_member_owner =
            matches!(member_type_fallback, Some(LuaType::Function)) && is_std_global;
        // Ordinary methods on named instances/class tables are projected to a broad
        // `Function` by type-side member query; the member identity must still be carried
        // back so call inference can parse `---@return` from the member signature.
        // `Signature` also needs the member identity (especially stdlib `---@class mathlib`
        // + `math = {}` runtime tables associated with the class).
        let needs_method_owner = self
            .model
            .member_info(&owner.ty, &lua_key)
            .and_then(|info| info.id)
            .is_some()
            && (matches!(member_type_fallback, Some(LuaType::Signature(_)))
                || (matches!(member_type_fallback, Some(LuaType::Function)) && !is_std_global));
        if let Some(ty) = &member_type_fallback
            && !matches!(ty, LuaType::Unknown)
            && !needs_member_owner
            && !needs_method_owner
        {
            // When a type-side member is projected to a broad Function, look up the full
            // signature only for members with method-level generics (e.g. `---@generic U = T`
            // method defaults need signature metadata). Ordinary class methods stay broad
            // Function to avoid disturbing existing param/return checks.
            if matches!(ty, LuaType::Function)
                && let Some(info) = self.model.member_info(&owner.ty, &lua_key)
                && let Some(member_id) = info.id
                && let Some(file_id) = info.file_id
                && let Some(facts) = self.model.file_facts_of(file_id)
                && let Some(member_def) = facts.member_by_id(&member_id)
                && let Some(value_syntax) = member_def.value_syntax
                && facts
                    .signature_by_closure(value_syntax)
                    .and_then(|sig| sig.docs.as_ref())
                    .is_some_and(|docs| !docs.generic_params.is_empty())
            {
                if let Some(fun) = self.model.type_of_signature_in_file(file_id, value_syntax) {
                    return Value {
                        ty: LuaType::DocFunction(Rc::new(fun)),
                        owner: Some(member_id),
                        closure_syntax: None,
                        receiver: receiver_ty.clone(),
                    };
                }
                let expr_ty = self.type_of_expr_inherit(value_syntax);
                if !matches!(expr_ty, LuaType::Unknown) {
                    return Value {
                        ty: expr_ty,
                        owner: Some(member_id),
                        closure_syntax: None,
                        receiver: receiver_ty.clone(),
                    };
                }
            }
            return Value {
                ty: ty.clone(),
                owner: None,
                closure_syntax: None,
                receiver: receiver_ty.clone(),
            };
        }
        if needs_method_owner
            && let Some(info) = self.model.member_info(&owner.ty, &lua_key)
            && let Some(member_id) = info.id
        {
            return Value {
                ty: member_type_fallback.clone().unwrap_or(LuaType::Function),
                owner: Some(member_id),
                closure_syntax: None,
                receiver: receiver_ty.clone(),
            };
        }

        // Members of global tables (`math` / `table`) often hang on the global Name owner:
        // look up the Name owner from the TableConst's corresponding Decl name.
        if let LuaType::TableConst(_table) = &owner.ty
            && let Some(SemanticId::Decl(decl_key)) = &owner.owner
            && let Some(facts) = self.model.file_facts_of(decl_key.file_id)
            && let Some(decl) = facts.decl_by_id(&SemanticId::Decl(decl_key.clone()))
        {
            let name_owner = SemanticId::Name(decl.name.clone());
            let members = self.model.members_of_owner(&name_owner);
            let member = match key {
                LuaMemberKey::Name(name) => members.into_iter().find(|m| &m.name == name),
                LuaMemberKey::Integer(_) => members.into_iter().find(|m| {
                    self.model
                        .file_facts_of(m.file_id)
                        .and_then(|facts| facts.member_by_id(&m.id))
                        .is_some_and(|member| &member.key == key)
                }),
                _ => None,
            };
            if let Some(member) = member {
                let mut ty = self
                    .model
                    .type_of_member(&member.id)
                    .unwrap_or(LuaType::Unknown);
                if matches!(ty, LuaType::Unknown | LuaType::Function)
                    && let Some(facts) = self.model.file_facts_of(member.file_id)
                    && let Some(member_def) = facts.member_by_id(&member.id)
                    && let Some(value_syntax) = member_def.value_syntax
                {
                    ty = self.type_of_expr_inherit(value_syntax);
                }
                return Value {
                    ty,
                    owner: Some(member.id.clone()),
                    closure_syntax: None,
                    receiver: receiver_ty.clone(),
                };
            }
        }
        if let Some(ty) = member_type_fallback {
            return Value {
                ty,
                owner: None,
                closure_syntax: None,
                receiver: receiver_ty,
            };
        }
        // Only named types have a closed member surface where a missing key is
        // definitely `nil`. Table literals and structural table types are open:
        // their fields may be added later or the inferred shape may be incomplete,
        // so a missing key is `Unknown`, not the worst-case `nil`.
        if self.model.has_closed_member_surface(&owner.ty) {
            return Value::plain(LuaType::Nil);
        }
        Value::plain(LuaType::Unknown)
    }

    /// Merge multiple callable members with the same key into a union (repeated `@field`
    /// overloads). Only merge when every same-key member is callable, to avoid changing the
    /// first-member semantics of ordinary repeated fields.
    fn overloaded_callable_member_type(
        &self,
        owner_ty: &LuaType,
        key: &LuaMemberKey,
    ) -> Option<LuaType> {
        let candidates = CallableCandidateSet::from_prefix_type(self.model, owner_ty, key);
        let mut types = Vec::new();
        for fun in candidates.candidates() {
            let ty = LuaType::DocFunction(Rc::new(fun.clone()));
            if !types.contains(&ty) {
                types.push(ty);
            }
        }
        if types.len() > 1 {
            Some(LuaType::from_vec(types))
        } else {
            None
        }
    }

    /// Resolve a built-in global function name: a global Name or a same-named Decl declared
    /// in the std lib. Follows local alias chains (`local runner = pcall`) but does not
    /// hijack user local functions.
    fn callee_builtin_name(&self, callee: &Value) -> Option<SmolStr> {
        match &callee.owner {
            Some(SemanticId::Name(name)) => Some(SmolStr::new(name.as_str())),
            Some(owner @ SemanticId::Decl(_)) => {
                let mut visited = HashSet::new();
                let mut current = owner.clone();
                loop {
                    if !visited.insert(current.clone()) {
                        return None;
                    }
                    let SemanticId::Decl(key) = &current else {
                        return None;
                    };
                    let facts = self.model.file_facts_of(key.file_id)?;
                    let decl = facts.decl_by_id(&current)?;
                    match decl.kind {
                        DeclKind::Global => return Some(decl.name.clone()),
                        DeclKind::Local { .. } => {
                            let value_syntax = decl.value_expr_syntax?;
                            let tree = self.model.syntax_tree_of(key.file_id)?;
                            let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
                            let LuaExpr::NameExpr(name_expr) = LuaExpr::cast(node)? else {
                                return None;
                            };
                            current = self.model.resolve_name(name_expr.get_position())?;
                        }
                        _ => return None,
                    }
                }
            }
            _ => None,
        }
    }

    /// Resolve a member call name (`table.unpack` -> `unpack`).
    /// Only enable built-in special cases for members of global named tables
    /// (stdlib/global objects), so user-class methods are not hijacked by names like
    /// `unpack`/`pcall`.
    fn callee_member_name(&self, callee: &Value) -> Option<SmolStr> {
        let SemanticId::Member(key) = callee.owner.as_ref()? else {
            return None;
        };
        let facts = self.model.file_facts_of(key.file_id)?;
        let member = facts.member_by_id(callee.owner.as_ref()?)?;
        if !matches!(member.owner, SemanticId::Name(_)) {
            return None;
        }
        Some(member.key.to_path().into())
    }

    fn call(
        &mut self,
        callee: Value,
        args: &[Value],
        colon_call: bool,
        generic_type_syntaxes: &[LuaSyntaxId],
    ) -> Value {
        // Calling an `any` callable still yields `any` (TS any propagation semantics).
        if callee.ty.is_any() {
            return Value::plain(LuaType::Any);
        }
        // Global built-in special cases (no signature to look up; dispatch by name).
        let builtin_name = self
            .callee_builtin_name(&callee)
            .or_else(|| self.callee_member_name(&callee));
        if let Some(name) = builtin_name {
            match name.as_str() {
                // setmetatable(t, mt) -> t; if mt.__index is a named type/class table, the
                // instance directly takes that type.
                "setmetatable" => {
                    let Some(first) = args.first() else {
                        return Value::plain(LuaType::Unknown);
                    };
                    if let Some(metatable) = args.get(1) {
                        let index_key = LuaMemberKey::Name(SmolStr::new("__index"));
                        if let Some(info) = self.model.member_info(&metatable.ty, &index_key) {
                            let index_ty = match &info.typ {
                                LuaType::Ref(_) | LuaType::Def(_) | LuaType::Generic(_) => {
                                    Some(info.typ.clone())
                                }
                                LuaType::TableConst(index_table)
                                    if table_const_class_type(self.model, index_table)
                                        .is_some() =>
                                {
                                    table_const_class_type(self.model, index_table)
                                }
                                _ => None,
                            };
                            if let Some(index_ty) = index_ty {
                                return Value {
                                    ty: index_ty,
                                    owner: first.owner.clone(),
                                    closure_syntax: None,
                                    receiver: first.receiver.clone(),
                                };
                            }
                        }
                    }
                    return first.clone();
                }
                // require("mod") / require(mod_var): string constant module name -> module export type.
                "require" => {
                    if let Some(module_name) = string_const_of(
                        &args
                            .first()
                            .map(|a| a.ty.clone())
                            .unwrap_or(LuaType::Unknown),
                    ) {
                        return Value::plain(self.model.require_module_type(&module_name));
                    }
                }
                // assert(x, ...): returns x when truthy (removing nil and false) and passes through
                // any following multi-returns.
                "assert" => {
                    if let Some(arg) = args.first() {
                        let ty = remove_nil_from_type(arg.ty.clone());
                        let ty = remove_false_from_type(ty);
                        return Value::plain(ty);
                    }
                    return Value::plain(LuaType::Unknown);
                }
                // pcall(f, ...): true/false + callback returns; the VM only provides the
                // first boolean slot, the rest come from the callback return.
                "pcall" | "xpcall" => {
                    let callback_ret = args.first().and_then(|arg| {
                        let call_args: Vec<CallArg> = args[1..]
                            .iter()
                            .map(|a| CallArg {
                                ty: a.ty.clone(),
                                closure_syntax: a.closure_syntax,
                            })
                            .collect();
                        pcall_callback_ret(
                            self.model,
                            &arg.ty,
                            arg.owner.as_ref(),
                            arg.closure_syntax,
                            &call_args,
                        )
                    });
                    if let Some((callback_ret, include_error_string)) = callback_ret {
                        return Value::plain(pcall_return_type(callback_ret, include_error_string));
                    }
                    return Value::plain(LuaType::Boolean);
                }
                // table.unpack(t): expand a table literal's integer-key members into
                // multi-returns in order.
                "unpack" => {
                    let Some(arg) = args.first() else {
                        return Value::plain(LuaType::Unknown);
                    };
                    if let LuaType::TableConst(table) = &arg.ty {
                        let owner = SemanticId::member(table.file_id, table.value);
                        let members = self.model.members_of_owner(&owner);
                        let mut indexed: Vec<(i64, LuaType)> = Vec::new();
                        for m in members.iter() {
                            if let Some(facts) = self.model.file_facts_of(m.file_id)
                                && let Some(member) = facts.member_by_id(&m.id)
                            {
                                if let LuaMemberKey::Integer(i) = &member.key {
                                    let ty = if let Some(value_syntax) = member.value_syntax {
                                        self.type_of_expr_inherit(value_syntax)
                                    } else {
                                        self.model.type_of_member(&m.id).unwrap_or(LuaType::Unknown)
                                    };
                                    indexed.push((*i, ty));
                                }
                            }
                        }
                        indexed.sort_by_key(|(i, _)| *i);
                        let types = indexed.into_iter().map(|(_, ty)| ty).collect::<Vec<_>>();
                        return Value::plain(LuaType::Variadic(Rc::new(VariadicType::Multi(
                            types,
                        ))));
                    }
                    // `table.unpack(number[])`: array elements can contain nil, so return
                    // unbounded `number?`; the global `unpack` (Lua 5.1) treats the table as
                    // a dense array in table constructors and does not add extra nil.
                    if let LuaType::Array(array) = &arg.ty {
                        let base = array.get_base().clone();
                        let element = if matches!(callee.owner, Some(SemanticId::Member(_))) {
                            LuaType::from_vec(vec![base, LuaType::Nil])
                        } else {
                            base
                        };
                        return Value::plain(LuaType::Variadic(Rc::new(VariadicType::Repeat(
                            element,
                        ))));
                    }
                    return Value::plain(LuaType::Unknown);
                }
                // select(n, ...) / select('#', ...)
                "select" => {
                    let values = VariadicType::Multi(
                        args.iter()
                            .skip(1)
                            .map(|arg| widen_const(&arg.ty))
                            .collect(),
                    );
                    // Nested result sequences can have an unbounded tail.
                    if let Some(first) = args.first() {
                        if let LuaType::StringConst(s) | LuaType::DocStringConst(s) = &first.ty {
                            if s.as_str() == "#" {
                                return Value::plain(match values.get_max_len() {
                                    Some(count) => LuaType::IntegerConst(count as i64),
                                    None => LuaType::Integer,
                                });
                            }
                        }
                    }

                    let n = args
                        .first()
                        .and_then(|arg| match arg.ty {
                            LuaType::IntegerConst(i)
                            | LuaType::DocIntegerConst(i)
                            | LuaType::FlagConst(_, i) => Some(i as usize),
                            _ => None,
                        })
                        .unwrap_or(1)
                        .max(1);
                    let tail = values.get_new_variadic_from(n - 1);
                    if tail.get_max_len() == Some(0) {
                        return Value::plain(LuaType::Nil);
                    }
                    return Value::plain(LuaType::Variadic(Rc::new(tail)));
                }
                _ => {}
            }
        }

        // Collect candidate signatures: declaration/member docs (including overloads) are
        // preferred, then the function value type; named aliases (`A = A | fun(): integer`)
        // are expanded to get inner function candidates.
        let candidates = self.callable_candidates(&callee);
        // For class-table receivers (`local a = {}` + `---@class a`), pass the class
        // reference type to implicit self/constructor params instead of the bare TableConst,
        // otherwise `a:create()` binds T to table.
        let match_receiver = callee.receiver.as_ref().map(|receiver| {
            receiver_class_type(self.model, receiver).unwrap_or_else(|| receiver.clone())
        });
        let Some((callee_fun, mut bindings)) = self
            .select_callable(&candidates, args, colon_call, match_receiver.as_ref())
            .or_else(|| {
                self.select_callable_partial(&candidates, args, colon_call, match_receiver.as_ref())
            })
        else {
            return Value::plain(LuaType::Unknown);
        };

        // Explicit call generics: `f--[[@<string, number>]]()` binds directly in function
        // generic-param order.
        for (index, syntax) in generic_type_syntaxes.iter().enumerate() {
            if let Some(tpl) = callee_fun.get_generic_params().get(index) {
                let ty = self
                    .model
                    .doc_type_lua_in(self.model.file_id(), *syntax, &[]);
                bindings.insert(tpl.get_tpl_id(), ty);
            }
        }

        // Fill unresolved function generics with defaults/constraints; class-method defaults
        // may reference class generics (`U = T`).
        let class_map = callee
            .receiver
            .as_ref()
            .and_then(|receiver| class_generic_map(self.model, receiver))
            .unwrap_or_default();
        for param in callee_fun.get_generic_params() {
            if bindings.contains_key(&param.get_tpl_id()) {
                continue;
            }
            if let Some(default) = param.get_default_type() {
                let default = substitute_named_refs(default, &class_map);
                bindings.insert(param.get_tpl_id(), default);
            } else if let Some(constraint) = param.get_constraint() {
                let constraint = substitute_named_refs(constraint, &class_map);
                bindings.insert(param.get_tpl_id(), constraint);
            }
        }
        // Defaults may reference earlier generics (`U = T[]`); iteratively substitute until stable.
        for _ in 0..callee_fun.get_generic_params().len().max(1) {
            let mut changed = false;
            let mut name_bindings: HashMap<String, LuaType> = class_map.clone();
            for param in callee_fun.get_generic_params() {
                if let Some(value) = bindings.get(&param.get_tpl_id()) {
                    name_bindings.insert(param.get_name().to_string(), value.clone());
                }
            }
            for param in callee_fun.get_generic_params() {
                if let Some(value) = bindings.get(&param.get_tpl_id()).cloned() {
                    let new_value = substitute_named_refs(&value, &name_bindings);
                    let new_value = unify::substitute(&new_value, &bindings);
                    if new_value != value {
                        changed = true;
                    }
                    bindings.insert(param.get_tpl_id(), new_value);
                }
            }
            if !changed {
                break;
            }
        }

        // The first param of a colon-called member function type is often `self`, which is
        // absent from the actual arg list. Closure arg indices must align with function
        // param indices (e.g. `obj:event(fn)`'s fn corresponds to param 1).
        let callback_param_offset = if colon_call
            && callee_fun
                .get_params()
                .first()
                .is_some_and(|(name, ty)| name == "self" || matches!(ty, Some(LuaType::SelfInfer)))
        {
            1
        } else {
            0
        };
        let receiver_ty = callee.receiver.clone();

        // Closure args: substitute the callee's function-typed params and fill the param environment.
        for (index, arg) in args.iter().enumerate() {
            if let Some(closure_syntax) = arg.closure_syntax {
                let Some(callback_param_ty) = callee_fun
                    .get_params()
                    .get(index + callback_param_offset)
                    .and_then(|p| p.1.clone())
                else {
                    continue;
                };
                let callback_param_ty =
                    bind_signature_generics(&callback_param_ty, callee_fun.get_generic_params());
                let callback_ty = unify::substitute(&callback_param_ty, &bindings);
                let Some(callback_fun) = callback_fun_from_param(self.model, &callback_ty) else {
                    continue;
                };
                for (param_idx, callback_param) in callback_fun.get_params().iter().enumerate() {
                    if let Some(param_ty) = &callback_param.1 {
                        let mut substituted = unify::substitute(param_ty, &bindings);
                        if let Some(self_ty) = &receiver_ty {
                            substituted = replace_self_type(&substituted, self_ty);
                        }
                        if let LuaType::Variadic(variadic) = &substituted {
                            let slot_types: Vec<LuaType> = match variadic.as_ref() {
                                VariadicType::Repeat(base) => vec![base.clone()],
                                VariadicType::Base(base) => {
                                    if let LuaType::Tuple(tuple) = base {
                                        tuple.get_types().to_vec()
                                    } else {
                                        vec![base.clone()]
                                    }
                                }
                                VariadicType::Multi(types) => types.clone(),
                            };
                            for (offset, slot_ty) in slot_types.iter().enumerate() {
                                self.closure_params
                                    .insert((closure_syntax, param_idx + offset), slot_ty.clone());
                            }
                        } else {
                            self.closure_params
                                .insert((closure_syntax, param_idx), substituted);
                        }
                    }
                }
            }
        }
        // Table-literal args (`fnA({ hook = function(obj) ... end })`): fill params from the
        // expected object field signatures.
        for (index, arg) in args.iter().enumerate() {
            if !matches!(arg.ty, LuaType::TableConst(_)) {
                continue;
            }
            let Some(param_ty) = callee_fun
                .get_params()
                .get(index + callback_param_offset)
                .and_then(|p| p.1.clone())
            else {
                continue;
            };
            let param_ty = bind_signature_generics(&param_ty, callee_fun.get_generic_params());
            let param_ty = unify::substitute(&param_ty, &bindings);
            if !matches!(param_ty, LuaType::Unknown | LuaType::Any) {
                self.bind_table_literal_closure_params(&arg.ty, &param_ty, &bindings);
            }
        }
        // Closure-arg return back-inference: after the param environment is filled, use the
        // real closure body return type to complete callback return generics (e.g. in
        // `map(list, function(item) return item end)`, U = T = string).
        for (index, arg) in args.iter().enumerate() {
            let Some(closure_syntax) = arg.closure_syntax else {
                continue;
            };
            let Some(callback_param_ty) = callee_fun
                .get_params()
                .get(index + callback_param_offset)
                .and_then(|p| p.1.clone())
            else {
                continue;
            };
            let callback_param_ty =
                bind_signature_generics(&callback_param_ty, callee_fun.get_generic_params());
            let callback_ty = unify::substitute(&callback_param_ty, &bindings);
            if let LuaType::DocFunction(callback_fun) = callback_ty {
                // `fun(): R...` variadic returns are handled uniformly by call/return checks;
                // closure-body inference tends to merge multi-return slots into a single R, so
                // skip higher-order return inference here.
                if matches!(callback_fun.get_ret(), LuaType::Variadic(_)) {
                    continue;
                }
                let closure_ret = self.closure_return_type_with_env(closure_syntax);
                if !matches!(closure_ret, LuaType::Unknown | LuaType::Any) {
                    let _ = unify_call_bindings(
                        self.model,
                        callback_fun.get_ret(),
                        &closure_ret,
                        &mut bindings,
                    );
                }
            }
        }
        // apply / higher-order callback return back-inference: "call" the actual callback
        // value with the later args and use the real return type to complete callback return
        // generics (`apply(run, cb)`'s R = run(cb)).
        for (index, arg) in args.iter().enumerate() {
            let Some(callback_param_ty) = callee_fun
                .get_params()
                .get(index + callback_param_offset)
                .and_then(|p| p.1.clone())
            else {
                continue;
            };
            let callback_param_ty =
                bind_signature_generics(&callback_param_ty, callee_fun.get_generic_params());
            let LuaType::DocFunction(original_callback_fun) = &callback_param_ty else {
                continue;
            };
            let original_callback_ret = original_callback_fun.get_ret().clone();
            let callback_ty = unify::substitute(&callback_param_ty, &bindings);
            let LuaType::DocFunction(callback_fun) = callback_ty else {
                continue;
            };
            // Call the actual callback value (only with the later args) and bind its result
            // to the callback return. Closure literals also participate in overload selection
            // via their signatures and follow the same apply path as named callbacks.
            let callback_value_ty = if let Some(closure_syntax) = arg.closure_syntax {
                self.model
                    .type_of_signature(closure_syntax)
                    .map(|fun| LuaType::DocFunction(Rc::new(fun)))
                    .unwrap_or_else(|| arg.ty.clone())
            } else {
                arg.ty.clone()
            };
            let callback_value = Value {
                ty: callback_value_ty,
                owner: arg.owner.clone(),
                closure_syntax: None,
                receiver: arg.receiver.clone(),
            };
            let callback_args = args.get(index + 1..).unwrap_or(&[]);
            if self.callback_call_depth >= 8 {
                continue;
            }
            // Prefer return inference with the filled param environment for closure literals:
            // it sees `---@as` / flow casts inside the body, avoiding the apply path using
            // bare VM table identity to overwrite callback return generics. Variadic returns
            // (`R...`) still go through the apply path to preserve multi-return slot semantics.
            let callback_ret = if let Some(closure_syntax) = arg.closure_syntax
                && !matches!(original_callback_ret, LuaType::Variadic(_))
            {
                let ret = self.closure_return_type_with_env(closure_syntax);
                if !matches!(ret, LuaType::Unknown | LuaType::Any) {
                    ret
                } else {
                    self.callback_call_depth += 1;
                    let ret = self.call(callback_value.clone(), callback_args, false, &[]);
                    self.callback_call_depth -= 1;
                    ret.ty
                }
            } else {
                self.callback_call_depth += 1;
                let ret = self.call(callback_value.clone(), callback_args, false, &[]);
                self.callback_call_depth -= 1;
                ret.ty
            };
            if !matches!(callback_ret, LuaType::Unknown | LuaType::Any) {
                self.bind_callback_return(
                    &original_callback_ret,
                    callback_fun.get_ret(),
                    &callback_ret,
                    &mut bindings,
                );
            } else {
                // Returning Unknown may also mean a structural generic overload was selected
                // (e.g. `fun(): unknown`). Only override the fallback when the actual callback
                // has a matching structural (DocFunction-param) overload.
                let call_args: Vec<CallArg> = callback_args
                    .iter()
                    .map(|a| CallArg {
                        ty: a.ty.clone(),
                        closure_syntax: a.closure_syntax,
                    })
                    .collect();
                let has_structural_overload =
                    self.callable_candidates(&callback_value).iter().any(|fun| {
                        fun.get_params()
                            .iter()
                            .any(|(_, ty)| matches!(ty, Some(LuaType::DocFunction(_))))
                            && match_call_candidate(self.model, fun, &call_args, false, None)
                                .is_some()
                    });
                if has_structural_overload {
                    self.bind_callback_return(
                        &original_callback_ret,
                        callback_fun.get_ret(),
                        &LuaType::Unknown,
                        &mut bindings,
                    );
                }
            }
        }

        let mut ret = self.substituted_call_return(&callee, &callee_fun, &bindings);
        // Directly callable unions: when multiple same-priority candidates match (union types
        // or ordinary `---@overload` in higher-order callback return projections), take the
        // union of return types. Ordinary direct calls still keep the first best candidate,
        // avoiding stdlib overloads (e.g. math.min) unexpectedly becoming multi-return unions.
        if (self.callback_call_depth > 0 || matches!(callee.ty, LuaType::Union(_)))
            && candidates.len() > 1
        {
            let call_args: Vec<CallArg> = args
                .iter()
                .map(|arg| CallArg {
                    ty: arg.ty.clone(),
                    closure_syntax: arg.closure_syntax,
                })
                .collect();
            let candidate_set = CallableCandidateSet::new(candidates.clone());
            let all_best = candidate_set.select_all(
                self.model,
                &call_args,
                colon_call,
                match_receiver.as_ref(),
            );
            if all_best.len() > 1 {
                let mut returns = Vec::new();
                for (fun, bindings) in &all_best {
                    let candidate_ret = self.substituted_call_return(&callee, fun, bindings);
                    if !returns.contains(&candidate_ret) {
                        returns.push(candidate_ret);
                    }
                }
                ret = if returns.len() == 1 {
                    returns.pop().expect("len checked")
                } else {
                    LuaType::from_vec(returns)
                };
            }
        }
        // Class generics directly referenced in method returns (e.g. T in `T[K]`) must be
        // substituted by the receiver instance too.
        let ret = callee
            .receiver
            .as_ref()
            .and_then(|receiver| class_generic_map(self.model, receiver))
            .map(|class_map| substitute_named_refs(&ret, &class_map))
            .unwrap_or(ret);
        let call_self_ty = if colon_call {
            callee.receiver.as_ref().and_then(|receiver| {
                receiver_class_type(self.model, receiver).or_else(|| Some(receiver.clone()))
            })
        } else {
            call_operator_self_type(self.model, &callee.ty).or_else(|| {
                if matches!(callee.ty, LuaType::TableConst(_)) {
                    // For `setmetatable({}, { __call = function(self) ... end })`, the call
                    // operator's first param is the table itself, so `---@return self` should
                    // be replaced with that table type.
                    Some(callee.ty.clone())
                } else {
                    callee.receiver.as_ref().and_then(|receiver| {
                        receiver_class_type(self.model, receiver).or_else(|| Some(receiver.clone()))
                    })
                }
            })
        };
        let ret = call_self_ty
            .as_ref()
            .map(|self_ty| {
                let effective_self_ty = instantiate_self_type_with_call_generics(
                    self.model,
                    self_ty,
                    &callee_fun,
                    &bindings,
                );
                replace_self_type(&ret, &effective_self_ty)
            })
            .unwrap_or(ret);
        // Unbound generic params in the call result must not leak as bare TplRefs; degrade
        // them all to Unknown.
        let allowed_tpls: HashSet<GenericTplId> = HashSet::new();
        let ret = sanitize_unresolved_generics_with_model(self.model, &ret, &allowed_tpls);
        let ret = self.expand_unpack_return(ret);
        let ret = self.expand_returned_variadic_function(ret, args, &callee_fun);
        Value::plain(ret)
    }

    /// Bind the actual callback call result to the original callback return generic (R / R...).
    /// Prefer locating TplRefs in the unsubstituted original return type; complex return
    /// types fall back to structural unify.
    fn bind_callback_return(
        &self,
        original_callback_ret: &LuaType,
        substituted_callback_ret: &LuaType,
        callback_ret: &LuaType,
        bindings: &mut unify::TplBindings,
    ) {
        match original_callback_ret {
            LuaType::TplRef(tpl) => {
                bindings.insert(tpl.get_tpl_id(), callback_ret.clone());
            }
            LuaType::Variadic(v) => {
                if let VariadicType::Base(LuaType::TplRef(tpl)) = v.as_ref() {
                    bindings.insert(tpl.get_tpl_id(), callback_ret.clone());
                } else if matches!(v.as_ref(), VariadicType::Multi(_)) {
                    let _ = unify_call_bindings(
                        self.model,
                        original_callback_ret,
                        callback_ret,
                        bindings,
                    );
                } else {
                    let _ = unify_call_bindings(
                        self.model,
                        substituted_callback_ret,
                        callback_ret,
                        bindings,
                    );
                }
            }
            _ => {
                let _ = unify_call_bindings(
                    self.model,
                    substituted_callback_ret,
                    callback_ret,
                    bindings,
                );
            }
        }
    }

    /// Field closures in table-literal args: fill the closure param environment using field
    /// signatures from the expected object type. Supports callback inference inside
    /// structural params like `fnA({ hook = function(obj) ... end })`.
    fn bind_table_literal_closure_params(
        &mut self,
        table_ty: &LuaType,
        expected_ty: &LuaType,
        bindings: &unify::TplBindings,
    ) {
        let LuaType::TableConst(table) = table_ty else {
            return;
        };
        let owner = SemanticId::member(table.file_id, table.value);
        let Some(tree) = self.model.syntax_tree_of(table.file_id) else {
            return;
        };
        let root = tree.get_red_root();
        for member_ref in self.model.members_of_owner(&owner).iter() {
            let Some(facts) = self.model.file_facts_of(member_ref.file_id) else {
                continue;
            };
            let Some(member) = facts.member_by_id(&member_ref.id) else {
                continue;
            };
            let Some(value_syntax) = member.value_syntax else {
                continue;
            };
            let Some(node) = value_syntax.to_node_from_root(&root) else {
                continue;
            };
            let Some(closure) = LuaClosureExpr::cast(node) else {
                continue;
            };
            let Some(field_ty) = self.model.member_type(expected_ty, &member.key) else {
                continue;
            };
            let field_ty = expand_alias_generic(self.model, &field_ty);
            let Some(fun) = callback_fun_from_param(self.model, &field_ty) else {
                continue;
            };
            let closure_syntax = closure.get_syntax_id();
            for (param_idx, (_, param_ty)) in fun.get_params().iter().enumerate() {
                if let Some(param_ty) = param_ty {
                    let mut ty = unify::substitute(param_ty, bindings);
                    if !matches!(expected_ty, LuaType::Unknown | LuaType::Any) {
                        ty = replace_self_type(&ty, expected_ty);
                    }
                    self.closure_params.insert((closure_syntax, param_idx), ty);
                }
            }
        }
    }

    /// Evaluate a closure body's return type under the already-filled closure param
    /// environment. Used for higher-order generic closure-return back-inference
    /// (`fun(item: T): U` + `return item`).
    pub(crate) fn closure_return_type_with_env(&self, closure_syntax: LuaSyntaxId) -> LuaType {
        if self.model.is_closure_return_in_progress(closure_syntax) {
            return LuaType::Unknown;
        }
        self.model.begin_closure_return_infer(closure_syntax);
        let ty = self.compute_closure_return_type_with_env(closure_syntax);
        self.model.end_closure_return_infer(closure_syntax);
        ty
    }

    fn compute_closure_return_type_with_env(&self, closure_syntax: LuaSyntaxId) -> LuaType {
        let Some(tree) = self.model.syntax_tree() else {
            return LuaType::Unknown;
        };
        let root = tree.get_red_root();
        let Some(node) = closure_syntax.to_node_from_root(&root) else {
            return LuaType::Unknown;
        };
        let Some(closure) = LuaClosureExpr::cast(node) else {
            return LuaType::Unknown;
        };
        let mut types = Vec::new();
        for ret in closure.descendants::<LuaReturnStat>().filter(|ret| {
            ret.ancestors::<LuaClosureExpr>()
                .next()
                .is_some_and(|owner| owner.get_syntax_id() == closure_syntax)
        }) {
            let exprs: Vec<_> = ret.get_expr_list().collect();
            let mut slots = Vec::new();
            for (index, expr) in exprs.iter().enumerate() {
                let expr_syntax = expr.get_syntax_id();
                let mut ty = self.type_of_expr_inherit(expr_syntax);
                let flow_ty = type_of_expr_with_cast(self.model, expr_syntax, ExprCastMode::All);
                if !matches!(flow_ty, LuaType::Unknown | LuaType::Any) && flow_ty != ty {
                    ty = flow_ty;
                }
                if index + 1 < exprs.len() {
                    ty = ty.get_result_slot_type(0).unwrap_or(LuaType::Nil);
                }
                slots.push(ty);
            }
            // Values in one return form a sequence; different return statements
            // form alternatives. `return true, ...` keeps its boolean prefix.
            let ty = if slots.len() == 1 {
                slots.pop().expect("len checked")
            } else {
                LuaType::Variadic(Rc::new(VariadicType::Multi(slots)))
            };
            if !matches!(ty, LuaType::Unknown | LuaType::Any) && !types.contains(&ty) {
                types.push(ty);
            }
        }
        if self.model.file_facts().is_some_and(|facts| !facts.is_meta)
            && semantic_db::query::closure_can_fall_through(
                self.model.db(),
                self.model.file_id(),
                &closure,
            )
        {
            types.push(LuaType::Variadic(Rc::new(VariadicType::Multi(Vec::new()))));
        }
        if types.is_empty() {
            LuaType::Unknown
        } else if types.len() == 1 {
            super::return_value_type(types.pop().expect("len checked"))
        } else {
            super::return_value_type(LuaType::from_vec(types))
        }
    }

    /// `std.Unpack<T>`: expand T (table literal/array/tuple) into multiple returns.
    fn expand_unpack_return(&self, ty: LuaType) -> LuaType {
        // For `T...` where T is a tuple/mapped tuple: expand the single tuple slot into
        // multi-return slots.
        if let LuaType::Variadic(variadic) = &ty {
            if let VariadicType::Multi(types) = variadic.as_ref() {
                return LuaType::Variadic(Rc::new(VariadicType::Multi(
                    types
                        .iter()
                        .cloned()
                        .map(|ty| self.expand_unpack_return(ty))
                        .collect(),
                )));
            }
            if let VariadicType::Base(base) = variadic.as_ref() {
                let slots: Option<Vec<LuaType>> = match base {
                    LuaType::Tuple(tuple) => Some(tuple.get_types().to_vec()),
                    LuaType::Object(object) => {
                        let mut indexed: Vec<(i64, LuaType)> = Vec::new();
                        for (key, ty) in object.get_fields() {
                            if let LuaMemberKey::Integer(i) = key {
                                indexed.push((*i, ty.clone()));
                            }
                        }
                        indexed.sort_by_key(|(i, _)| *i);
                        Some(indexed.into_iter().map(|(_, ty)| ty).collect())
                    }
                    _ => None,
                };
                if let Some(slots) = slots
                    && !slots.is_empty()
                {
                    return LuaType::Variadic(Rc::new(VariadicType::Multi(slots)));
                }
            }
        }
        let LuaType::Call(call) = &ty else {
            return ty;
        };
        if call.get_call_kind() != LuaAliasCallKind::Unpack {
            return ty;
        }
        let Some(operand) = call.get_operands().first() else {
            return ty;
        };
        match operand {
            LuaType::TableConst(table) => {
                let owner = SemanticId::member(table.file_id, table.value);
                let mut indexed: Vec<(i64, LuaType)> = Vec::new();
                for m in self.model.members_of_owner(&owner).iter() {
                    if let Some(facts) = self.model.file_facts_of(m.file_id)
                        && let Some(member) = facts.member_by_id(&m.id)
                    {
                        if let LuaMemberKey::Integer(i) = &member.key {
                            let value = if let Some(value_syntax) = member.value_syntax {
                                self.type_of_expr_inherit(value_syntax)
                            } else {
                                self.model.type_of_member(&m.id).unwrap_or(LuaType::Unknown)
                            };
                            indexed.push((*i, value));
                        }
                    }
                }
                indexed.sort_by_key(|(i, _)| *i);
                LuaType::Variadic(Rc::new(VariadicType::Multi(
                    indexed.into_iter().map(|(_, v)| v).collect(),
                )))
            }
            LuaType::Array(array) => {
                let element = LuaType::from_vec(vec![array.get_base().clone(), LuaType::Nil]);
                LuaType::Variadic(Rc::new(VariadicType::Repeat(element)))
            }
            LuaType::Tuple(tuple) => {
                LuaType::Variadic(Rc::new(VariadicType::Multi(tuple.get_types().to_vec())))
            }
            LuaType::Object(object) => {
                let mut indexed: Vec<(i64, LuaType)> = Vec::new();
                for (key, ty) in object.get_fields() {
                    let LuaMemberKey::Name(name) = key else {
                        continue;
                    };
                    let s = name.as_str();
                    if s.starts_with('[')
                        && s.ends_with(']')
                        && let Ok(i) = s[1..s.len() - 1].parse::<i64>()
                    {
                        indexed.push((i, ty.clone()));
                    }
                }
                indexed.sort_by_key(|(i, _)| *i);
                LuaType::Variadic(Rc::new(VariadicType::Multi(
                    indexed.into_iter().map(|(_, v)| v).collect(),
                )))
            }
            _ => ty,
        }
    }

    /// After instantiating a higher-order generic returned function
    /// `fun(...: T...): R...`, if T is a tuple, expand it into fixed-length params; also try
    /// to preserve the argument function's original param names
    /// (`async_create(locaf)` -> `fun(a, b, c)`).
    fn expand_returned_variadic_function(
        &self,
        ret: LuaType,
        args: &[Value],
        callee_fun: &LuaFunctionType,
    ) -> LuaType {
        let LuaType::DocFunction(fun) = &ret else {
            return ret;
        };
        if fun.get_params().len() != 1 {
            return ret;
        }
        let (_, param_ty) = &fun.get_params()[0];
        let Some(LuaType::Variadic(variadic)) = param_ty else {
            return ret;
        };
        let Some(arg_fun) = args.iter().find_map(|arg| match &arg.ty {
            LuaType::DocFunction(f) => Some(f.as_ref().clone()),
            _ => arg
                .closure_syntax
                .and_then(|closure| self.model.type_of_signature(closure)),
        }) else {
            return ret;
        };
        let prefix_first = self.returned_variadic_is_prefix(callee_fun);
        let params = match variadic.as_ref() {
            VariadicType::Base(base) => match base {
                LuaType::Tuple(tuple) => {
                    if arg_fun.get_params().len() < tuple.get_types().len() {
                        return ret;
                    }
                    if prefix_first {
                        // For `fun(...:T..., cb: ...)`, `T...` is before `cb`: take prefix params.
                        let end = tuple.get_types().len();
                        arg_fun.get_params()[..end].to_vec()
                    } else {
                        // For `curry(foo, 'a')`'s `fun(_:T1..., _:T2...)` returning the T2 tail
                        // slot: take suffix params.
                        let start = arg_fun.get_params().len() - tuple.get_types().len();
                        arg_fun.get_params()[start..].to_vec()
                    }
                }
                LuaType::TplRef(_) | LuaType::Unknown | LuaType::Any | LuaType::Never => {
                    // Unbound variadic generic keeps `fun(...: T...)`; do not fix it to the
                    // argument function's params prematurely.
                    return ret;
                }
                _ => arg_fun.get_params().to_vec(),
            },
            VariadicType::Multi(_) | VariadicType::Repeat(_) => return ret,
        };
        let mut ret_ty = sanitize_unresolved_generics(fun.get_ret(), &HashSet::new());
        // After degradation, an unbound `R...` should not retain the "unknown variadic return"
        // shape; treat it as Unknown directly.
        if let LuaType::Variadic(variadic) = &ret_ty
            && matches!(variadic.as_ref(), VariadicType::Base(LuaType::Unknown))
        {
            ret_ty = LuaType::Unknown;
        }
        LuaType::DocFunction(Rc::new(LuaFunctionType::new(
            fun.get_async_state(),
            fun.is_colon_define(),
            false,
            params,
            ret_ty,
            None,
        )))
    }

    /// Determine whether a single variadic generic slot in the returned function is a prefix
    /// in the source function params (there are ordinary/callback params after it) or a
    /// suffix (last variadic slot, e.g. `curry`'s `T2...`). This decides whether to take the
    /// argument function's prefix or suffix params when expanding to fixed-length params.
    fn returned_variadic_is_prefix(&self, callee_fun: &LuaFunctionType) -> bool {
        let LuaType::DocFunction(return_fun) = callee_fun.get_ret() else {
            return false;
        };
        let Some((_, Some(LuaType::Variadic(return_v)))) = return_fun.get_params().first() else {
            return false;
        };
        let VariadicType::Base(return_base) = return_v.as_ref() else {
            return false;
        };
        let LuaType::TplRef(return_tpl) = return_base else {
            return false;
        };
        for (_, param_ty) in callee_fun.get_params() {
            let Some(LuaType::DocFunction(source_fun)) = param_ty else {
                continue;
            };
            let params = source_fun.get_params();
            for (idx, (_, ty)) in params.iter().enumerate() {
                let Some(LuaType::Variadic(v)) = ty else {
                    continue;
                };
                let VariadicType::Base(base) = v.as_ref() else {
                    continue;
                };
                let LuaType::TplRef(tpl) = base else {
                    continue;
                };
                if tpl.get_tpl_id() == return_tpl.get_tpl_id() {
                    return idx + 1 < params.len();
                }
            }
        }
        false
    }

    /// Call return: if the signature has `---@return_overload`, re-merge return slots after
    /// binding generics; otherwise directly substitute the candidate function's return type.
    fn substituted_call_return(
        &self,
        callee: &Value,
        callee_fun: &LuaFunctionType,
        bindings: &unify::TplBindings,
    ) -> LuaType {
        let owner_info = callee.owner.as_ref().and_then(|owner| match owner {
            SemanticId::Decl(key) => {
                let facts = self.model.file_facts_of(key.file_id)?;
                let decl = facts.decl_by_id(owner)?;
                Some((key.file_id, decl.value_expr_syntax?))
            }
            SemanticId::Member(key) => {
                let facts = self.model.file_facts_of(key.file_id)?;
                let member = facts.member_by_id(owner)?;
                Some((key.file_id, member.value_syntax?))
            }
            _ => None,
        });
        if let Some((file_id, value_syntax)) = owner_info {
            if let Some(facts) = self.model.file_facts_of(file_id)
                && let Some(signature) = facts.signature_by_closure(value_syntax)
                && let Some(docs) = signature.docs.as_ref()
                && !docs.return_overload_rows.is_empty()
            {
                let scope = self.model.doc_type_scope(file_id, &docs.generic_params);
                return self.return_overload_types_lua(docs, &scope, Some(bindings));
            }
        }
        let ret = bind_signature_generics(callee_fun.get_ret(), callee_fun.get_generic_params());
        let ret = unify::substitute(&ret, bindings);
        let ret = expand_alias_generic(self.model, &ret);
        let ret = eval_conditionals(self.model, &ret);
        // `---@param ... T...` + `---@return T`: T is bound at the call site to the whole
        // variadic sequence (tuple). In "return that variadic sequence" semantics, the tuple
        // must expand into multiple return slots rather than being returned as one tuple value.
        if is_variadic_tuple_return(callee_fun, &ret)
            && let LuaType::Tuple(tuple) = &ret
            && !tuple.get_types().is_empty()
        {
            return LuaType::Variadic(Rc::new(VariadicType::Multi(tuple.get_types().to_vec())));
        }
        ret
    }

    /// Call candidates: signature docs (main signature + `---@overload`) take priority over
    /// an already projected `DocFunction`.
    fn callable_candidates(&self, callee: &Value) -> Vec<LuaFunctionType> {
        if let Some(owner) = &callee.owner
            && let Some(candidates) = self.signature_candidates(owner)
            && !candidates.is_empty()
        {
            return candidates;
        }

        if let LuaType::DocFunction(fun) = &callee.ty {
            return vec![fun.as_ref().clone()];
        }

        // The runtime table from `---@class Foo` + `local Foo = {}` is both a class table
        // and a callable object: calling `Foo()` directly should use the class's
        // `---@overload fun(...)` / `---@operator call`.
        if let Some(class_ty) = receiver_class_type(self.model, &callee.ty) {
            let mut visited = Vec::new();
            let candidates = self.expand_callable_types(&class_ty, &mut visited);
            if !candidates.is_empty() {
                return candidates;
            }
        }

        // Constructor class table produced by `meta("Class")`: `Class(...)` forwards to the
        // constructor method named by `---@[constructor("init")]` and uses class generic args
        // to infer the instance type.
        if let Some(attribute) = self.constructor_attribute_for_callee(&callee)
            && let Some(fun) = constructor_candidate(self.model, &callee.ty, &attribute)
        {
            return vec![fun];
        }

        // Recursive alias / union: expand and take function components.
        let mut visited = Vec::new();
        let candidates = self.expand_callable_types(&callee.ty, &mut visited);
        if candidates.is_empty() {
            // `setmetatable({}, { __call = ... })`: the table literal itself has no
            // signature, but the `__call` on its metatable makes it callable.
            if let Some(fun) = self.setmetatable_call_candidate(&callee) {
                return vec![fun];
            }
        }
        candidates
    }

    /// Resolve the `__call` candidate from a `setmetatable(t, mt)` initializer.
    ///
    /// Only handles callees whose declaration/table identity is directly created by
    /// `setmetatable(...)`; the candidate removes the first receiver param of `__call`
    /// (Lua's call operator automatically passes the called table).
    fn setmetatable_call_candidate(&self, callee: &Value) -> Option<LuaFunctionType> {
        let LuaType::TableConst(table) = &callee.ty else {
            return None;
        };
        Self::setmetatable_call_candidate_for_table(self.model, table)
    }

    /// Table identity -> `__call` metamethod candidate (shared by VM call and the
    /// `callable_functions` diagnostic).
    pub(crate) fn setmetatable_call_candidate_for_table(
        model: &SemanticModel,
        table: &InFiled<rowan::TextRange>,
    ) -> Option<LuaFunctionType> {
        let metatable_ty = metatable_type(model, None, Some(table))?;
        let call_info =
            model.member_info(&metatable_ty, &LuaMemberKey::Name(SmolStr::new("__call")))?;
        let call_file = call_info.file_id?;
        let call_member = call_info.id?;
        let facts = model.file_facts_of(call_file)?;
        let member = facts.member_by_id(&call_member)?;
        let value_syntax = member.value_syntax?;
        let mut fun = model.type_of_signature_in_file(call_file, value_syntax)?;
        // `---@return self` on a table-literal field may not be attached to a function
        // signature (semantic attaches the field doc to the member); for the `__call`
        // metamethod, when the return type is missing, treat it as the called table itself.
        if matches!(fun.get_ret(), LuaType::Unknown) {
            fun = LuaFunctionType::new(
                fun.get_async_state(),
                false,
                fun.is_variadic(),
                fun.get_params().to_vec(),
                LuaType::SelfInfer,
                Some(fun.get_generic_params().to_vec()),
            );
        }
        let mut params = fun.get_params().to_vec();
        // `__call`'s first param is the receiver (`self` or `_`), implicitly passed by the
        // call operator.
        if !params.is_empty() {
            params.remove(0);
        }
        Some(LuaFunctionType::new(
            fun.get_async_state(),
            false,
            fun.is_variadic(),
            params,
            fun.get_ret().clone(),
            Some(fun.get_generic_params().to_vec()),
        ))
    }

    /// Constructor attribute for a class-table callee: only named type definitions
    /// (Ref/Def) are recognized, and the runtime value factory call is traced back.
    fn constructor_attribute_for_callee(&self, callee: &Value) -> Option<ConstructorAttribute> {
        let id = match &callee.ty {
            LuaType::Ref(id) | LuaType::Def(id) => id,
            _ => return None,
        };
        let def = self.model.type_def_of(id)?;
        self.model.constructor_attribute_of_type(&def.id)
    }

    /// Single-identity candidate projection (no cross-file global expansion).
    pub(crate) fn callable_candidates_for_owner_single(
        &self,
        owner: &SemanticId,
    ) -> Option<Vec<LuaFunctionType>> {
        self.signature_candidates_single(owner)
    }

    /// Cross-file overload wrapper.
    ///
    /// A global declaration is overloadable across files: collect every same-name
    /// global declaration and concatenate their single-signature candidates.
    /// The expansion uses [`Self::signature_candidates_single`] to avoid recursion.
    fn signature_candidates(&self, owner: &SemanticId) -> Option<Vec<LuaFunctionType>> {
        if let SemanticId::Decl(key) = owner {
            let facts = self.model.file_facts_of(key.file_id)?;
            let decl = facts.decl_by_id(owner)?;
            if matches!(decl.kind, DeclKind::Global) {
                let decls = self
                    .model
                    .global_decls_named_for_file(key.file_id, decl.name.as_str());
                if decls.len() > 1 {
                    let mut out = Vec::new();
                    for decl in decls {
                        if let Some(mut candidates) = self.signature_candidates_single(&decl) {
                            out.append(&mut candidates);
                        }
                    }
                    return (!out.is_empty()).then_some(out);
                }
            }
        }
        self.signature_candidates_single(owner)
    }

    /// Single-identity signature projection: main signature + `---@overload`.
    fn signature_candidates_single(&self, owner: &SemanticId) -> Option<Vec<LuaFunctionType>> {
        let (file_id, value_syntax) = match owner {
            SemanticId::Decl(key) => {
                let facts = self.model.file_facts_of(key.file_id)?;
                let decl = facts.decl_by_id(owner)?;
                (key.file_id, decl.value_expr_syntax?)
            }
            SemanticId::Member(key) => {
                let facts = self.model.file_facts_of(key.file_id)?;
                let member = facts.member_by_id(owner)?;
                (key.file_id, member.value_syntax?)
            }
            SemanticId::Name(name) => {
                // Cross-file global overloads: a global call owns `Name("f")`, but
                // every file may declare a same-named global function. Collect all
                // declarations so call-site selection can pick by argument types.
                let decls = self.model.global_decls_named_primary(name.as_str());
                if decls.is_empty() {
                    return None;
                }
                let mut out = Vec::new();
                for decl in decls {
                    if let Some(mut candidates) = self.signature_candidates(&decl) {
                        out.append(&mut candidates);
                    }
                }
                return (!out.is_empty()).then_some(out);
            }
            _ => return None,
        };
        let facts = self.model.file_facts_of(file_id)?;
        let signature = facts.signature_by_closure(value_syntax)?;
        // `---@version`-hidden declarations must not contribute call candidates.
        if signature
            .docs
            .as_ref()
            .is_some_and(|docs| !self.model.versions_visible(&docs.versions))
        {
            return None;
        }
        // Runtime member methods without doc annotations: use signature projection (param
        // names + inferred return + is_colon_define). Decls (plain functions) still prefer
        // the existing `callee.ty` DocFunction (generic docs etc.) to avoid a no-doc body
        // projection overriding `---@type fun<T>...` declared types.
        if signature.docs.is_none() {
            if matches!(owner, SemanticId::Member(_)) {
                let fun = self
                    .model
                    .type_of_signature_in_file(file_id, value_syntax)?;
                return Some(vec![fun]);
            }
            return None;
        }
        let projection = self.signature_projection(file_id, signature)?;
        let mut out = projection.overloads;
        out.extend(projection.main);
        Some(out)
    }

    /// Project one definition, keeping its main signature separate from overloads.
    pub(crate) fn signature_projection(
        &self,
        file_id: FileId,
        signature: &Signature,
    ) -> Option<SignatureProjection> {
        let docs = signature.docs.as_ref()?;
        let scope = self.model.doc_type_scope(file_id, &docs.generic_params);
        let mut overloads = Vec::new();
        for overload_syntax in &docs.overloads {
            if let Some(fun) = self.doc_func_from_syntax(*overload_syntax, &scope, false) {
                overloads.push(fun);
            }
        }
        Some(SignatureProjection {
            main: self.main_signature_function(signature, &scope),
            overloads,
        })
    }

    /// Main signature (`---@param` + `---@return`), preserving variadic params and multi-returns.
    fn main_signature_function(
        &self,
        signature: &Signature,
        scope: &DocTypeScope,
    ) -> Option<LuaFunctionType> {
        let docs = signature.docs.as_ref()?;
        let is_variadic = signature.is_variadic;
        let mut params = Vec::new();
        for name in &signature.param_names {
            let mut ty = docs
                .param_types
                .iter()
                .find(|(param_name, _)| param_name == name)
                .map(|(_, syntax)| self.model.project_doc_type_in_scope(*syntax, scope))
                .unwrap_or(LuaType::Any);
            if docs.nullable_params.iter().any(|n| n == name) {
                ty = LuaType::make_nullable(ty);
            }
            params.push((name.to_string(), Some(ty)));
        }

        let mut ret = self.return_overload_types_lua(docs, scope, None);
        // Parameter docs must not hide inferred return slots.
        if matches!(ret, LuaType::Unknown)
            && docs.returns.is_empty()
            && docs.return_overloads.is_empty()
        {
            let generic_names: Vec<_> = scope
                .params
                .iter()
                .map(|param| param.name.clone())
                .collect();
            ret = self.model.signature_return_type(
                scope.file_id,
                signature.closure_syntax,
                signature,
                &generic_names,
            );
            ret = bind_signature_generics(&ret, &scope.templates);
        }
        let async_state = if docs.is_async {
            AsyncState::Async
        } else {
            AsyncState::None
        };
        Some(LuaFunctionType::new(
            async_state,
            signature.is_method,
            is_variadic,
            params,
            ret,
            Some(scope.templates.clone()),
        ))
    }

    /// `---@return_overload` multi-return slot merge (union across rows, missing slots
    /// filled with nil).
    fn return_overload_types_lua(
        &self,
        docs: &SignatureDoc,
        scope: &DocTypeScope,
        bindings: Option<&unify::TplBindings>,
    ) -> LuaType {
        if docs.return_overload_rows.is_empty() {
            return self
                .model
                .project_return_types_in_scope(&docs.returns, scope);
        }

        fn flatten_row_types(
            types: &[LuaType],
            fixed: &mut Vec<LuaType>,
            tail: &mut Option<LuaType>,
        ) {
            for ty in types {
                match ty {
                    LuaType::Variadic(variadic) => match variadic.as_ref() {
                        VariadicType::Base(base) | VariadicType::Repeat(base) => {
                            if tail.is_none() {
                                *tail = Some(base.clone());
                            }
                        }
                        VariadicType::Multi(inner_types) => {
                            flatten_row_types(inner_types, fixed, tail);
                        }
                    },
                    _ => fixed.push(ty.clone()),
                }
            }
        }

        let mut rows: Vec<Vec<LuaType>> = Vec::new();
        let mut row_tails: Vec<Option<LuaType>> = Vec::new();
        let mut index = 0;
        for &len in &docs.return_overload_rows {
            let end = (index + len).min(docs.return_overloads.len());
            let raw_row: Vec<LuaType> = docs.return_overloads[index..end]
                .iter()
                .map(|(_, syntax)| {
                    let ty = self.model.project_doc_type_in_scope(*syntax, scope);
                    if let Some(bindings) = bindings {
                        unify::substitute(&ty, bindings)
                    } else {
                        ty
                    }
                })
                .collect();
            let mut fixed = Vec::new();
            let mut tail = None;
            flatten_row_types(&raw_row, &mut fixed, &mut tail);
            rows.push(fixed);
            row_tails.push(tail);
            index = end;
        }

        let main_types: Vec<LuaType> = docs
            .returns
            .iter()
            .map(|syntax| {
                let ty = self.model.project_doc_type_in_scope(*syntax, scope);
                if let Some(bindings) = bindings {
                    unify::substitute(&ty, bindings)
                } else {
                    ty
                }
            })
            .collect();

        let use_prefix = !main_types.is_empty()
            && !main_types
                .iter()
                .any(|ty| matches!(ty, LuaType::Variadic(_)));
        let mut all_rows = rows.clone();
        let mut all_tails = row_tails.clone();
        if !use_prefix && !main_types.is_empty() {
            let mut fixed = Vec::new();
            let mut tail = None;
            flatten_row_types(&main_types, &mut fixed, &mut tail);
            all_rows.insert(0, fixed);
            all_tails.insert(0, tail);
        }
        let has_variadic = all_tails.iter().any(|tail| tail.is_some());

        let fixed_count = all_rows.iter().map(|row| row.len()).max().unwrap_or(0);
        let mut slots = Vec::new();
        for slot in 0..fixed_count {
            if use_prefix && slot < main_types.len() {
                slots.push(main_types[slot].clone());
                continue;
            }
            let mut components = if use_prefix {
                vec![LuaType::Nil]
            } else {
                Vec::new()
            };
            for (row, tail) in all_rows.iter().zip(all_tails.iter()) {
                let ty = if slot < row.len() {
                    row[slot].clone()
                } else if let Some(base) = tail {
                    base.clone()
                } else {
                    LuaType::Nil
                };
                match ty {
                    LuaType::Union(union) => {
                        for member in union.iter() {
                            if !components.contains(member) {
                                components.push(member.clone());
                            }
                        }
                    }
                    _ => {
                        if !components.contains(&ty) {
                            components.push(ty);
                        }
                    }
                }
            }
            slots.push(LuaType::union(components));
        }

        if has_variadic {
            let mut tail_components = if use_prefix {
                vec![LuaType::Nil]
            } else {
                Vec::new()
            };
            let tail_rows: Vec<_> = if use_prefix {
                rows.iter().zip(row_tails.iter()).collect()
            } else {
                all_rows.iter().zip(all_tails.iter()).collect()
            };
            for (_, tail) in tail_rows {
                if let Some(base) = tail {
                    match base {
                        LuaType::Union(union) => {
                            for member in union.iter() {
                                if !tail_components.contains(member) {
                                    tail_components.push(member.clone());
                                }
                            }
                        }
                        _ => {
                            if !tail_components.contains(base) {
                                tail_components.push(base.clone());
                            }
                        }
                    }
                } else if !tail_components.contains(&LuaType::Nil) {
                    tail_components.push(LuaType::Nil);
                }
            }
            let tail_ty = LuaType::union(tail_components);
            slots.push(LuaType::Variadic(Rc::new(VariadicType::Base(tail_ty))));
        }

        if slots.len() == 1 {
            slots.pop().expect("len checked")
        } else {
            LuaType::Variadic(Rc::new(VariadicType::Multi(slots)))
        }
    }

    /// `---@overload fun(...)` / `fun(...)` doc node -> function type.
    fn doc_func_from_syntax(
        &self,
        syntax: LuaSyntaxId,
        scope: &DocTypeScope,
        is_method: bool,
    ) -> Option<LuaFunctionType> {
        let tree = self.model.syntax_tree_of(scope.file_id)?;
        let root = tree.get_red_root();
        let node = syntax.to_node_from_root(&root)?;
        let doc_ty = LuaDocType::cast(node)?;
        match doc_ty {
            LuaDocType::Func(func) => Some(self.doc_func_from_ast(&func, scope, is_method)),
            _ => None,
        }
    }

    /// Build a function type from the `LuaDocType::Func` AST.
    pub(crate) fn doc_func_from_ast(
        &self,
        func: &LuaDocFuncType,
        outer_scope: &DocTypeScope,
        is_method: bool,
    ) -> LuaFunctionType {
        // A function type's own generic declarations shadow same-named outer generics (when
        // `fun<T>(value: T): T` is returned inside an outer `---@generic T`, T is the returned
        // function's generic, not the outer T).
        let mut own_generics: Vec<DocGenericParam> = Vec::new();
        if let Some(decl_list) = func.get_generic_decl_list() {
            for decl in decl_list.get_generic_decl() {
                if let Some(token) = decl.get_name_token() {
                    own_generics.push(DocGenericParam::new(
                        SmolStr::new(token.get_name_text()),
                        decl.get_constraint_type().map(|t| t.get_syntax_id()),
                        decl.get_default_type().map(|t| t.get_syntax_id()),
                        decl.has_const_modifier(),
                        decl.is_variadic(),
                    ));
                }
            }
        }
        let has_own_generics = !own_generics.is_empty();
        let own_scope = has_own_generics.then(|| {
            self.model
                .doc_type_scope(outer_scope.file_id, &own_generics)
        });
        let scope = own_scope.as_ref().unwrap_or(outer_scope);

        let mut params = Vec::new();
        let mut is_variadic = false;
        for param in func.get_params() {
            if param.is_dots() {
                is_variadic = true;
            }
            let name = param
                .get_name_token()
                .map(|token| token.get_name_text().to_string())
                .unwrap_or_else(|| {
                    if param.is_dots() {
                        "...".to_string()
                    } else {
                        String::new()
                    }
                });
            let mut ty = match param.get_type() {
                Some(doc_ty) => self.model.project_doc_type_node(&doc_ty, scope),
                None => LuaType::Unknown,
            };
            if param.is_nullable() && !ty.is_nullable() {
                ty = LuaType::from_vec(vec![ty, LuaType::Nil]);
            }
            params.push((name, Some(ty)));
        }

        let ret = match func.get_return_type_list() {
            Some(list) => {
                let mut types = Vec::new();
                for ret in list.get_return_type_list() {
                    if let (_, Some(ret_type)) = ret.get_name_and_type() {
                        types.push(self.model.project_doc_type_node(&ret_type, scope));
                    }
                }
                if types.is_empty() {
                    LuaType::Unknown
                } else if types.len() == 1 {
                    types.pop().unwrap_or(LuaType::Unknown)
                } else {
                    LuaType::Variadic(Rc::new(VariadicType::Multi(types)))
                }
            }
            None => LuaType::Unknown,
        };

        // Overloads need the same nested generic bindings as the main signature.
        let mut fun = LuaFunctionType::new(
            if func.is_async() {
                AsyncState::Async
            } else if func.is_sync() {
                AsyncState::Sync
            } else {
                AsyncState::None
            },
            is_method,
            is_variadic,
            params,
            ret,
            Some(scope.templates.clone()),
        );
        if has_own_generics {
            fun = reassign_function_generics_to_func_ids(fun);
        }
        fun
    }

    /// Expand function candidates in named aliases / unions / intersections /
    /// `---@overload` / `---@operator call`.
    fn expand_callable_types(
        &self,
        ty: &LuaType,
        visited: &mut Vec<LuaTypeDeclId>,
    ) -> Vec<LuaFunctionType> {
        match ty {
            LuaType::DocFunction(fun) => vec![fun.as_ref().clone()],
            LuaType::Union(union) => union
                .into_vec()
                .iter()
                .flat_map(|component| self.expand_callable_types(component, visited))
                .collect(),
            LuaType::Intersection(intersection) => intersection
                .get_types()
                .iter()
                .flat_map(|component| self.expand_callable_types(component, visited))
                .collect(),
            LuaType::Ref(id) | LuaType::Def(id) => {
                if visited.contains(id) {
                    return Vec::new();
                }
                visited.push(id.clone());
                let mut out = Vec::new();
                if let Some(def) = self.model.type_def_of(id)
                    && def.kind == TypeDefKind::Alias
                    && let Some(target) = expand_alias_head(self.model, ty)
                {
                    out = self.expand_callable_types(&target, visited);
                }
                if out.is_empty()
                    && let Some(def) = self.model.type_def_of(id)
                {
                    if !def.call_overloads.is_empty() {
                        let scope = self.model.doc_type_scope(def.file_id, &def.generic_params);
                        for syntax in &def.call_overloads {
                            if let Some(fun) = self.doc_func_from_syntax(*syntax, &scope, false) {
                                out.push(fun);
                            }
                        }
                    }
                    if let Some(facts) = self.model.file_facts_of(def.file_id)
                        && let Some(op) = facts.operator_of(&def.id, "call")
                    {
                        out.push(self.model.call_operator_type(def.file_id, op));
                    }
                }
                visited.pop();
                out
            }
            LuaType::Generic(generic) => {
                let base_id = generic.get_base_type_id();
                if visited.contains(&base_id) {
                    return Vec::new();
                }
                visited.push(base_id.clone());
                let mut out = Vec::new();
                if let Some(def) = self.model.type_def_of(&base_id)
                    && def.kind == TypeDefKind::Alias
                    && let Some(target) = expand_alias_head(self.model, ty)
                {
                    out = self.expand_callable_types(&target, visited);
                }
                if out.is_empty()
                    && let Some(def) = self.model.type_def_of(&base_id)
                {
                    if !def.call_overloads.is_empty() {
                        let scope = self.model.doc_type_scope(def.file_id, &def.generic_params);
                        for syntax in &def.call_overloads {
                            if let Some(fun) = self.doc_func_from_syntax(*syntax, &scope, false) {
                                out.push(fun);
                            }
                        }
                    }
                    if let Some(facts) = self.model.file_facts_of(def.file_id)
                        && let Some(op) = facts.operator_of(&def.id, "call")
                    {
                        out.push(self.model.call_operator_type(def.file_id, op));
                    }
                }
                visited.pop();
                out
            }
            LuaType::Call(_) | LuaType::Conditional(_) | LuaType::Mapped(_) => {
                expand_alias_head(self.model, ty)
                    .map(|expanded| self.expand_callable_types(&expanded, visited))
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    /// Candidate selection: among candidates where all params unify successfully, take the
    /// highest score (literal/function structural exact matches preferred).
    fn select_callable(
        &self,
        candidates: &[LuaFunctionType],
        args: &[Value],
        colon_call: bool,
        receiver: Option<&LuaType>,
    ) -> Option<(LuaFunctionType, unify::TplBindings)> {
        let call_args: Vec<CallArg> = args
            .iter()
            .map(|arg| CallArg {
                ty: arg.ty.clone(),
                closure_syntax: arg.closure_syntax,
            })
            .collect();
        select_callable(self.model, candidates, &call_args, colon_call, receiver)
    }

    /// Fallback selection when no candidate fully matches: allow a plain `... T` to infer
    /// generics from the first actual arg.
    fn select_callable_partial(
        &self,
        candidates: &[LuaFunctionType],
        args: &[Value],
        colon_call: bool,
        receiver: Option<&LuaType>,
    ) -> Option<(LuaFunctionType, unify::TplBindings)> {
        let call_args: Vec<CallArg> = args
            .iter()
            .map(|arg| CallArg {
                ty: arg.ty.clone(),
                closure_syntax: arg.closure_syntax,
            })
            .collect();
        select_callable_partial(self.model, candidates, &call_args, colon_call, receiver)
    }
}

/// Whether an owner identity directly corresponds to a global class table name (the
/// declaration name of a `Decl`/`Name`).
fn owner_is_class_table_name(model: &SemanticModel, owner: &SemanticId, class_name: &str) -> bool {
    match owner {
        SemanticId::Name(name) => name.as_str() == class_name,
        SemanticId::Decl(key) => model
            .file_facts_of(key.file_id)
            .and_then(|facts| facts.decl_by_id(&SemanticId::Decl(key.clone())))
            .is_some_and(|decl| decl.name.as_str() == class_name),
        _ => false,
    }
}

/// Generate a "class-call candidate" function type for a constructor attribute.
///
/// The candidate's first param is fixed to the class table itself (acting as the
/// constructor method's implicit `self`); later params come from the constructor method's
/// user params. Function-level generics directly use the class's generic params, so
/// `Class("x")` can back-infer instance generics like `Class<string>`. The return type is
/// generated by attribute mode: `Doc` uses the constructor method's doc return, other modes
/// return an instance type with class generic args.
fn constructor_candidate(
    model: &SemanticModel,
    class_ty: &LuaType,
    attribute: &ConstructorAttribute,
) -> Option<LuaFunctionType> {
    let (LuaType::Ref(id) | LuaType::Def(id)) = class_ty else {
        return None;
    };
    let def = model.type_def_of(id)?;
    let key = LuaMemberKey::Name(attribute.name.clone());
    let member_info = model
        .member_infos_with_key(class_ty, &key)
        .into_iter()
        .next()
        .or_else(|| {
            // Methods on a global class table (`function ClassB:init`) hang on
            // `Name("ClassB")`, while member-type collection only covers TypeDef/runtime Decl
            // identities; query the Name owner directly here.
            model
                .members_of_owner(&SemanticId::name(def.name.clone()))
                .into_iter()
                .find(|member| member.name == attribute.name)
                .map(|member| MemberInfo {
                    key: key.clone(),
                    typ: model.type_of_member(&member.id).unwrap_or(LuaType::Unknown),
                    id: Some(member.id.clone()),
                    file_id: Some(member.file_id),
                    is_method: true,
                })
        })?;
    let member_file = member_info.file_id?;
    let member_id = member_info.id?;
    let facts = model.file_facts_of(member_file)?;
    let member = facts.member_by_id(&member_id)?;
    let value_syntax = member.value_syntax?;
    let method_fun = model.type_of_signature_in_file(member_file, value_syntax)?;
    // `member.value_syntax` is the closure-syntax key used by `signature_by_closure`.
    // `return_mode = "default"` prefers the constructor's documented return type and
    // falls back to the class instance when the method has no explicit `@return`.
    let has_documented_return = facts
        .signature_by_closure(value_syntax)
        .and_then(|signature| signature.docs.as_ref())
        .is_some_and(|docs| !docs.returns.is_empty());

    let class_generics = model.generic_tpls_with_metadata(def.file_id, &def.generic_params);

    let mut params = Vec::new();
    let mut has_self_param = false;
    for (name, ty) in method_fun.get_params() {
        let is_self = name == "self" || matches!(&ty, Some(LuaType::SelfInfer));
        has_self_param |= is_self;
        if attribute.strip_self && is_self {
            continue;
        }
        let ty = ty
            .as_ref()
            .map(|ty| bind_signature_generics(ty, &class_generics))
            // An implicit `self` parameter often has no declared type; give the
            // retained receiver an explicit `self` type so arity/type checks see it.
            .or_else(|| is_self.then_some(LuaType::SelfInfer));
        params.push((name.clone(), ty));
    }
    // Colon-defined methods (`function Class:init(...)`) do not list the implicit
    // receiver in their signature; add it back when `self` is not stripped.
    if !attribute.strip_self && member_info.is_method && !has_self_param {
        params.insert(0, ("self".to_string(), Some(LuaType::SelfInfer)));
    }

    let ret = match attribute.return_mode {
        ConstructorReturnMode::Doc => {
            bind_signature_generics(method_fun.get_ret(), &class_generics)
        }
        ConstructorReturnMode::Default if has_documented_return => {
            bind_signature_generics(method_fun.get_ret(), &class_generics)
        }
        ConstructorReturnMode::SelfType | ConstructorReturnMode::Default => {
            constructor_return_instance(class_ty, &class_generics)
        }
    };

    Some(LuaFunctionType::new(
        AsyncState::None,
        false,
        method_fun.is_variadic(),
        params,
        ret,
        Some(class_generics),
    ))
}

/// Constructor call candidate for a class-table callee, using the `---@[constructor("name")]`
/// attribute attached to the `meta`-style factory that created the class.
pub(crate) fn constructor_call_candidate(
    model: &SemanticModel<'_>,
    class_ty: &LuaType,
) -> Option<LuaFunctionType> {
    let def = match class_ty {
        LuaType::Ref(id) | LuaType::Def(id) => model.type_def_of(id)?,
        _ => return None,
    };
    let attribute = model.constructor_attribute_of_type(&def.id)?;
    constructor_candidate(model, class_ty, &attribute)
}

fn constructor_return_instance(class_ty: &LuaType, generics: &[GenericTpl]) -> LuaType {
    if generics.is_empty() {
        return class_ty.clone();
    }
    let (LuaType::Ref(id) | LuaType::Def(id)) = class_ty else {
        return class_ty.clone();
    };
    let params = generics
        .iter()
        .map(|generic| LuaType::TplRef(Rc::new(generic.clone())))
        .collect();
    LuaType::Generic(Rc::new(LuaGenericType::new(id.clone(), params)))
}

pub(crate) fn widen_const(ty: &LuaType) -> LuaType {
    match ty {
        LuaType::StringConst(_) | LuaType::DocStringConst(_) => LuaType::String,
        LuaType::FlagConst(id, _) => LuaType::Ref(id.clone()),
        LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_) => LuaType::Integer,
        _ => ty.clone(),
    }
}

/// Used when collecting args for variadic slots: `... T...` treats each arg as a type slot,
/// so boolean literals must widen to `boolean` (ordinary generics keep literals for
/// return_overload-related flows).
pub(crate) fn widen_variadic_const(ty: &LuaType) -> LuaType {
    match ty {
        LuaType::BooleanConst(_) | LuaType::DocBooleanConst(_) => LuaType::Boolean,
        _ => widen_const(ty),
    }
}

/// Closures in generic param positions should use a "shallow signature": unannotated params
/// remain untyped (rather than `unknown`), and undeclared returns become `any`.
///
/// This is only for binding a closure literal as a **generic value** to `T` (e.g.
/// `---@generic T: Procedure; ---@param a T`). If the closure is in a callback param
/// (`fun(...: T...)`), the existing closure param/return inference is used instead.
pub(crate) fn shallow_closure_signature(
    model: &SemanticModel,
    closure_syntax: LuaSyntaxId,
) -> LuaType {
    let Some(fun) = model.type_of_signature(closure_syntax) else {
        return LuaType::Unknown;
    };
    let Some(facts) = model.file_facts() else {
        return LuaType::DocFunction(Rc::new(fun));
    };
    let has_explicit_return = facts
        .signature_by_closure(closure_syntax)
        .and_then(|sig| sig.docs.as_ref())
        .is_some_and(|docs| !docs.returns.is_empty() || !docs.return_overloads.is_empty());
    let params = fun
        .get_params()
        .iter()
        .map(|(name, ty)| {
            let ty = match ty {
                Some(LuaType::Unknown) => None,
                other => other.clone(),
            };
            (name.clone(), ty)
        })
        .collect();
    let ret = if has_explicit_return {
        fun.get_ret().clone()
    } else {
        LuaType::Any
    };
    LuaType::DocFunction(Rc::new(LuaFunctionType::new(
        fun.get_async_state(),
        fun.is_colon_define(),
        fun.is_variadic(),
        params,
        ret,
        Some(fun.get_generic_params().to_vec()),
    )))
}

/// Table-literal receiver -> the named type from its `---@class` annotation (e.g. stdlib
/// global `table` -> `tablelib`).
fn receiver_class_type(model: &SemanticModel, ty: &LuaType) -> Option<LuaType> {
    let LuaType::TableConst(table) = ty else {
        return None;
    };
    let facts = model.file_facts_of(table.file_id)?;
    let decl = facts
        .decls
        .iter()
        .find(|d| d.value_expr_syntax.map(|s| s.get_range()) == Some(table.value))?;
    let def = facts
        .type_defs
        .iter()
        .find(|def| def.owner_syntax.is_some() && def.owner_syntax == decl.owner_syntax)?;
    Some(model.type_def_ref(def))
}

/// When constructing a `self` return type, replace the class reference with an instance that
/// carries generic args.
///
/// For example, after calling the constructor overload
/// `GenericClass<T>`'s `fun(t: T): self` with `GenericClass(ext)`, `self` should be
/// `GenericClass<ExtendedClass>`; for a no-arg constructor `A<T>`, `fun(): self` is
/// `A<unknown>`.
fn instantiate_self_type_with_call_generics(
    model: &SemanticModel,
    self_ty: &LuaType,
    fun: &LuaFunctionType,
    bindings: &unify::TplBindings,
) -> LuaType {
    let (LuaType::Ref(id) | LuaType::Def(id)) = self_ty else {
        return self_ty.clone();
    };
    let Some(def) = model.type_def_of(id) else {
        return self_ty.clone();
    };
    if def.generic_params.is_empty() {
        return self_ty.clone();
    }
    let fun_bindings: HashMap<&str, &LuaType> = bindings
        .iter()
        .filter_map(|(tpl_id, ty)| {
            fun.get_generic_params()
                .iter()
                .find(|param| param.get_tpl_id() == *tpl_id)
                .map(|param| (param.get_name(), ty))
        })
        .collect();
    let params: Vec<LuaType> = def
        .generic_params
        .iter()
        .map(|param| {
            if let Some(bound) = fun_bindings.get(param.name.as_str()) {
                (*bound).clone()
            } else if let Some(default) = param.default {
                model.doc_type_lua_in(def.file_id, default, &def.generic_params)
            } else if let Some(constraint) = param.constraint {
                model.doc_type_lua_in(def.file_id, constraint, &def.generic_params)
            } else {
                LuaType::Unknown
            }
        })
        .collect();
    LuaType::Generic(Rc::new(LuaGenericType::new(id.clone(), params)))
}

/// Replace `self` placeholders in a type with the actual receiver type (for method-call
/// returns/params).
pub(crate) fn replace_self_type(ty: &LuaType, self_ty: &LuaType) -> LuaType {
    use LuaType::*;
    match ty {
        SelfInfer => self_ty.clone(),
        Array(array) => Array(Rc::new(LuaArrayType::from_base_type(replace_self_type(
            array.get_base(),
            self_ty,
        )))),
        Tuple(tuple) => Tuple(Rc::new(LuaTupleType::new(
            tuple
                .get_types()
                .iter()
                .map(|t| replace_self_type(t, self_ty))
                .collect(),
            tuple.status,
        ))),
        DocFunction(fun) => DocFunction(Rc::new(LuaFunctionType::new(
            fun.get_async_state(),
            fun.is_colon_define(),
            fun.is_variadic(),
            fun.get_params()
                .iter()
                .map(|(name, ty)| {
                    (
                        name.clone(),
                        ty.as_ref().map(|t| replace_self_type(t, self_ty)),
                    )
                })
                .collect(),
            replace_self_type(fun.get_ret(), self_ty),
            Some(fun.get_generic_params().to_vec()),
        ))),
        Object(object) => Object(Rc::new(LuaObjectType::new_with_fields(
            object
                .get_fields()
                .iter()
                .map(|(key, ty)| (key.clone(), replace_self_type(ty, self_ty)))
                .collect(),
            object
                .get_index_access()
                .iter()
                .map(|(key, ty)| {
                    (
                        replace_self_type(key, self_ty),
                        replace_self_type(ty, self_ty),
                    )
                })
                .collect(),
        ))),
        Union(union) => LuaType::union(union.iter().map(|t| replace_self_type(t, self_ty))),
        Intersection(intersection) => Intersection(Rc::new(LuaIntersectionType::new(
            intersection
                .get_types()
                .iter()
                .map(|t| replace_self_type(t, self_ty))
                .collect(),
        ))),
        Generic(generic) => Generic(Rc::new(LuaGenericType::new(
            generic.get_base_type_id(),
            generic
                .get_params()
                .iter()
                .map(|t| replace_self_type(t, self_ty))
                .collect(),
        ))),
        TableGeneric(generic) => TableGeneric(Rc::new(
            generic
                .iter()
                .map(|t| replace_self_type(t, self_ty))
                .collect(),
        )),
        Variadic(variadic) => Variadic(Rc::new(match variadic.as_ref() {
            VariadicType::Base(base) => VariadicType::Base(replace_self_type(base, self_ty)),
            VariadicType::Repeat(base) => VariadicType::Repeat(replace_self_type(base, self_ty)),
            VariadicType::Multi(types) => VariadicType::Multi(
                types
                    .iter()
                    .map(|t| replace_self_type(t, self_ty))
                    .collect(),
            ),
        })),
        Call(call) => Call(Rc::new(LuaAliasCallType::new(
            call.get_call_kind(),
            call.get_operands()
                .iter()
                .map(|t| replace_self_type(t, self_ty))
                .collect(),
        ))),
        Instance(instance) => Instance(Rc::new(LuaInstanceType::new(
            replace_self_type(instance.get_base(), self_ty),
            instance.get_range().clone(),
        ))),
        TypeGuard(guard) => TypeGuard(Rc::new(replace_self_type(guard, self_ty))),
        Conditional(conditional) => Conditional(Rc::new(LuaConditionalType::new(
            replace_self_type(conditional.get_checked_type(), self_ty),
            replace_self_type(conditional.get_extends_type(), self_ty),
            replace_self_type(conditional.get_true_type(), self_ty),
            replace_self_type(conditional.get_false_type(), self_ty),
            conditional.get_infer_params().to_vec(),
            conditional.has_new,
        ))),
        Mapped(mapped) => Mapped(Rc::new(LuaMappedType::new(
            mapped.param.clone(),
            replace_self_type(&mapped.value, self_ty),
            mapped.is_readonly,
            mapped.is_optional,
        ))),
        MultiLineUnion(union) => MultiLineUnion(Rc::new(LuaMultiLineUnion::new(
            union
                .get_unions()
                .iter()
                .map(|(ty, desc)| (replace_self_type(ty, self_ty), desc.clone()))
                .collect(),
        ))),
        _ => ty.clone(),
    }
}

fn resolve_function_ret_defaults(ty: &LuaType, fun: &LuaFunctionType) -> LuaType {
    match ty {
        LuaType::TplRef(tpl) => {
            for param in fun.get_generic_params() {
                if param.get_tpl_id() == tpl.get_tpl_id() {
                    if let Some(default) = param.get_default_type() {
                        return default.clone();
                    }
                    if let Some(constraint) = param.get_constraint() {
                        return constraint.clone();
                    }
                }
            }
            ty.clone()
        }
        LuaType::Union(union) => {
            LuaType::union(union.iter().map(|t| resolve_function_ret_defaults(t, fun)))
        }
        LuaType::Variadic(variadic) => {
            let resolved = match variadic.as_ref() {
                VariadicType::Base(base) => {
                    VariadicType::Base(resolve_function_ret_defaults(base, fun))
                }
                VariadicType::Repeat(base) => {
                    VariadicType::Repeat(resolve_function_ret_defaults(base, fun))
                }
                VariadicType::Multi(types) => VariadicType::Multi(
                    types
                        .iter()
                        .map(|t| resolve_function_ret_defaults(t, fun))
                        .collect(),
                ),
            };
            LuaType::Variadic(Rc::new(resolved))
        }
        _ => ty.clone(),
    }
}

fn primitive_accepts_const(param: &LuaType, arg: &LuaType) -> bool {
    matches!(
        (param, arg),
        (
            LuaType::Integer,
            LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_)
        ) | (
            LuaType::Number,
            LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_) | LuaType::FloatConst(_)
        ) | (
            LuaType::String,
            LuaType::StringConst(_) | LuaType::DocStringConst(_)
        ) | (
            LuaType::Boolean,
            LuaType::BooleanConst(_) | LuaType::DocBooleanConst(_)
        ) | (LuaType::Integer | LuaType::Number, LuaType::FlagConst(..))
    )
}

/// Project a subclass to a target base for inherited-generic unification.
/// This shares the enclosing query's evaluation budget, so even a finite search
/// may be incomplete. `None` means either no match or incomplete evaluation.
/// Queued matches remain available after exhaustion, so `Some` can also be provisional:
/// declaration-order DFS is retained, while model errors mark cached results incomplete.
fn super_generic_type(
    model: &SemanticModel,
    arg_ty: &LuaType,
    target_base: &LuaTypeDeclId,
) -> Option<LuaType> {
    use LuaType::*;
    if !matches!(arg_ty, Generic(_) | Ref(_) | Def(_)) {
        return None;
    }
    let evaluation = semantic_model::cache::TypeEvaluationScope::new(&model.cache)?;
    // Type keys are immutable; their OnceCell only caches a stable hash.
    #[allow(clippy::mutable_key_type)]
    let mut visited = HashSet::new();
    let mut pending = vec![(arg_ty.clone(), false)];
    while let Some((ty, is_base)) = pending.pop() {
        let (id, params): (&LuaTypeDeclId, Option<&[LuaType]>) = match &ty {
            Generic(generic) => (
                generic.get_base_type_id_ref(),
                Some(generic.get_params().as_slice()),
            ),
            Ref(id) | Def(id) => (id, None),
            Intersection(intersection) if is_base => {
                if visited.contains(&ty) || !evaluation.visit(&ty) {
                    continue;
                }
                visited.insert(ty.clone());
                pending.extend(
                    intersection
                        .get_types()
                        .iter()
                        .rev()
                        .map(|ty| (ty.clone(), true)),
                );
                continue;
            }
            _ => continue,
        };
        if is_base && id == target_base {
            return Some(ty);
        }
        // Each exact instance has the same bases throughout this lookup. Skip
        // cycles and completed shared subgraphs before charging them again.
        // Changed arguments remain distinct and use the existing work budget.
        if visited.contains(&ty) || !evaluation.visit(&ty) {
            continue;
        }
        visited.insert(ty.clone());
        pending.extend(model.base_types(id).into_iter().rev().map(|base| {
            let base = match params {
                Some(params) => model.substitute_generic_params(&base, params),
                None => base,
            };
            (base, true)
        }));
    }
    None
}

fn type_contains_any_tpl_id(ty: &LuaType, ids: &HashSet<GenericTplId>) -> bool {
    ty.any_nested_type(|t| matches!(t, LuaType::TplRef(tpl) if ids.contains(&tpl.get_tpl_id())))
}

pub(crate) fn unify_call_bindings(
    model: &SemanticModel,
    param: &LuaType,
    arg: &LuaType,
    bindings: &mut unify::TplBindings,
) -> bool {
    use LuaType::*;
    if let Some(value) = arg.as_integer_const() {
        if let Some(expected) = param.as_integer_const()
            && (matches!(arg, FlagConst(..)) || matches!(param, FlagConst(..)))
        {
            return expected == value;
        }
        if let Some(flags) = model.display_flag_enum(param) {
            return flags.contains(value);
        }
    }
    // Concrete masks use the same subset check as assignments. Unifying
    // unions by position or accepting just one arm loses invalid alternatives.
    if let (Array(expected), Array(actual)) = (param, arg)
        && !param.contain_tpl()
        && model.has_flag_branch(actual.get_base())
    {
        return model.type_check_subtype(actual.get_base(), expected.get_base());
    }
    if matches!(arg, Ref(_) | Def(_) | Generic(_) | Union(_)) {
        if (model.has_flag_branch(param) || model.display_flag_enum(param).is_some())
            && !param.contain_tpl()
        {
            return model.type_check_subtype(arg, param);
        }
        if matches!(param, Integer | Number | Union(_))
            && !param.contain_tpl()
            && expand_alias_head(model, arg).is_some_and(|ty| model.has_flag_branch(&ty))
        {
            return model.type_check_subtype(arg, param);
        }
    }
    match param {
        Unknown | Any => true,
        TplRef(tpl) => {
            if let TplRef(arg_tpl) = arg
                && arg_tpl.get_tpl_id() == tpl.get_tpl_id()
            {
                return true;
            }
            let tpl_id = tpl.get_tpl_id();
            if let Some(existing) = bindings.get(&tpl_id).cloned() {
                if existing == *arg {
                    return true;
                }
                // An already-inferred generic value may accept a more specific actual arg
                // (e.g. param is `function`, actual is `fun(): integer`; or param is a callback
                // structure and actual is a more detailed closure). This lets higher-order calls
                // like `apply(run, cb)` both infer from f's shape and check later args.
                if matches!(arg, Unknown | Any | Never) {
                    return true;
                }
                if model.type_check_subtype(arg, &existing) {
                    return true;
                }
                // The already-bound structure may still contain unfilled nested generics (e.g.
                // `fun(x: integer): T`); do one structural unify with the current arg to fill
                // them without changing the existing outer binding.
                if unify_call_bindings(model, &existing, arg, bindings) {
                    return true;
                }
                return false;
            }
            // `---@generic const T` or constrained generics (like `K extends keyof T`) keep
            // literals; ordinary generics widen per old behavior.
            let arg = if tpl.is_const() || tpl.get_constraint().is_some() {
                arg.clone()
            } else {
                widen_const(arg)
            };
            if !unify::unify_bindings(param, &arg, bindings) {
                return false;
            }
            if let Some(constraint) = tpl.get_constraint()
                && !matches!(constraint, Unknown | Call(_))
                && !model.type_check(&arg, constraint)
            {
                return false;
            }
            true
        }
        Variadic(param_variadic) => match param_variadic.as_ref() {
            VariadicType::Base(base) | VariadicType::Repeat(base) => match arg {
                Variadic(_) if matches!(param_variadic.as_ref(), VariadicType::Base(TplRef(_))) => {
                    unify_call_bindings(model, base, arg, bindings)
                }
                Variadic(arg_variadic) => match arg_variadic.as_ref() {
                    VariadicType::Base(arg_base) | VariadicType::Repeat(arg_base) => {
                        unify_call_bindings(model, base, arg_base, bindings)
                    }
                    VariadicType::Multi(arg_types) => {
                        if matches!(base, TplRef(_)) {
                            // `R...` needs the entire multi-return bound to generic R, not
                            // element by element.
                            unify_call_bindings(model, base, arg, bindings)
                        } else {
                            arg_types
                                .iter()
                                .all(|a| unify_call_bindings(model, base, a, bindings))
                        }
                    }
                },
                Unknown | Any => true,
                _ => unify_call_bindings(model, base, arg, bindings),
            },
            VariadicType::Multi(param_types) => {
                if let Some(Variadic(tail)) = param_types.last()
                    && let VariadicType::Base(base @ TplRef(_)) = tail.as_ref()
                {
                    if matches!(arg, Unknown | Any) {
                        return true;
                    }
                    let fixed_count = param_types.len() - 1;
                    for (index, param) in param_types[..fixed_count].iter().enumerate() {
                        let actual = arg.get_result_slot_type(index).unwrap_or(Nil);
                        if !unify_call_bindings(model, param, &actual, bindings) {
                            return false;
                        }
                    }
                    // For `First, Rest...`, slice result slots without losing repeated values.
                    let rest = match arg {
                        Variadic(variadic) => variadic.get_new_variadic_from(fixed_count),
                        _ => VariadicType::Multi(vec![arg.clone()])
                            .get_new_variadic_from(fixed_count),
                    };
                    let rest = Variadic(Rc::new(rest));
                    return unify_call_bindings(model, base, &rest, bindings);
                }
                match arg {
                    Variadic(arg_variadic) => match arg_variadic.as_ref() {
                        VariadicType::Multi(arg_types) if param_types.len() == arg_types.len() => {
                            for (p, a) in param_types.iter().zip(arg_types.iter()) {
                                if !unify_call_bindings(model, p, a, bindings) {
                                    return false;
                                }
                            }
                            true
                        }
                        _ => false,
                    },
                    Unknown | Any => true,
                    _ if param_types.len() == 1 => {
                        unify_call_bindings(model, &param_types[0], arg, bindings)
                    }
                    // A `R1, R...` param return is compatible with an actual function that returns
                    // only `R1`: the trailing variadic return may be empty.
                    _ if matches!(
                        param_types.last(),
                        Some(Variadic(v)) if matches!(v.as_ref(), VariadicType::Base(_))
                    ) && param_types.len() == 2 =>
                    {
                        unify_call_bindings(model, &param_types[0], arg, bindings)
                    }
                    _ => false,
                }
            }
        },
        Generic(param_generic) => {
            if let Generic(arg_generic) = arg {
                if param_generic.get_base_type_id() == arg_generic.get_base_type_id()
                    && param_generic.get_params().len() == arg_generic.get_params().len()
                {
                    return param_generic
                        .get_params()
                        .iter()
                        .zip(arg_generic.get_params())
                        .all(|(p, a)| unify_call_bindings(model, p, a, bindings));
                }
            }
            // Generic alias args (`A_StringHolder -> Holder<string>`) must be expanded to the
            // underlying structure before unifying/back-inferring with `Holder<T>` params.
            // `expand_alias_generic` only expands `Generic`-form aliases, so additional
            // bare-named alias expansion is added here.
            let expanded_arg = match arg {
                Ref(id) | Def(id) => model
                    .type_def_of(id)
                    .filter(|def| def.kind == TypeDefKind::Alias)
                    .and_then(|def| model.alias_target(&def))
                    .unwrap_or_else(|| arg.clone()),
                other => other.clone(),
            };
            let expanded_arg = expand_alias_generic(model, &expanded_arg);
            if &expanded_arg != arg {
                return unify_call_bindings(model, param, &expanded_arg, bindings);
            }
            // Subclass args (`C_StringHolder`, `C_StringHolderWith<table>`) may project onto
            // parent generics (`Holder<T>`), enabling `T` inference from `@param v Holder<T>`.
            if let Some(super_ty) =
                super_generic_type(model, arg, &param_generic.get_base_type_id())
            {
                return unify_call_bindings(model, param, &super_ty, bindings);
            }
            unify::unify_bindings(param, arg, bindings)
        }
        Table | TableConst(_) | TableGeneric(_) => true,
        Object(_param_object) => {
            if let Object(_arg_object) = arg {
                unify::unify_bindings(param, arg, bindings)
            } else {
                false
            }
        }
        DocFunction(param_fun) => {
            let expanded_arg = match arg {
                Ref(_) | Def(_) | Generic(_) => expand_alias_head(model, arg),
                _ => None,
            };
            let arg = expanded_arg.as_ref().unwrap_or(arg);
            if let DocFunction(arg_fun) = arg {
                let param_params = param_fun.get_params();
                let arg_params = arg_fun.get_params();
                let mut arg_index = 0;
                for (i, (param_name, param_ty)) in param_params.iter().enumerate() {
                    let Some(param_ty) =
                        param_ty.as_ref().filter(|ty| !matches!(ty, Unknown | Any))
                    else {
                        // An untyped fixed parameter still occupies a slot before the pack.
                        arg_index += usize::from(param_name != "...");
                        continue;
                    };
                    // Param is a variadic slot (`fun(...: T..., cb: ...)`): the variadic only
                    // consumes the actual function's params that come before the later ordinary
                    // params; remaining ordinary params continue matching.
                    if param_name == "..." || matches!(param_ty, Variadic(_)) {
                        let trailing = param_params[i + 1..]
                            .iter()
                            .filter(|(n, ty)| n != "..." && !matches!(ty, Some(Variadic(_))))
                            .count();
                        let consume = if let Variadic(variadic) = param_ty
                            && let VariadicType::Base(base) = variadic.as_ref()
                            && let TplRef(tpl) = base
                            && let Some(bound) = bindings.get(&tpl.get_tpl_id())
                        {
                            match bound {
                                Tuple(tuple) => tuple.get_types().len(),
                                Variadic(v) => {
                                    v.get_max_len().unwrap_or_else(|| match v.as_ref() {
                                        VariadicType::Multi(types) => types.len(),
                                        VariadicType::Base(_) | VariadicType::Repeat(_) => 1,
                                    })
                                }
                                _ => 1,
                            }
                        } else {
                            arg_params
                                .len()
                                .saturating_sub(arg_index)
                                .saturating_sub(trailing)
                        };
                        // `arg_index` can be past the end: the ordinary params before this
                        // slot advance it even when the callback declares fewer params.
                        let start = arg_index.min(arg_params.len());
                        let consume = consume.min(arg_params.len() - start);
                        let remaining: Vec<LuaType> = arg_params[start..start + consume]
                            .iter()
                            .enumerate()
                            .map(|(offset, (_, ty))| {
                                let ty = ty.clone().unwrap_or(Unknown);
                                if arg_fun.is_variadic()
                                    && start + offset + 1 == arg_params.len()
                                    && !matches!(ty, Variadic(_))
                                {
                                    Variadic(Rc::new(VariadicType::Repeat(ty)))
                                } else {
                                    ty
                                }
                            })
                            .collect();
                        // A fixed signature can establish the prefix length even
                        // if the prefix is empty or its parameters are untyped.
                        let has_fixed_suffix = trailing > 0
                            && !arg_fun.is_variadic()
                            && arg_params.len() - start >= trailing;
                        if let Variadic(variadic) = param_ty
                            && let VariadicType::Base(base) = variadic.as_ref()
                            && let TplRef(tpl) = base
                            && !bindings.contains_key(&tpl.get_tpl_id())
                            && (has_fixed_suffix
                                || arg_params[start..start + consume].iter().any(|(_, ty)| {
                                    ty.as_ref().is_some_and(|t| !matches!(t, Unknown | Any))
                                }))
                            && !remaining.iter().any(|t| {
                                matches!(
                                    t,
                                    Variadic(v)
                                        if matches!(
                                            v.as_ref(),
                                            VariadicType::Base(TplRef(inner))
                                                if inner.get_tpl_id() == tpl.get_tpl_id()
                                        )
                                )
                            })
                        {
                            // 固定参数保留参数包长度, 可变尾部保留重复或展开语义.
                            let pack_ty = if remaining.iter().any(|ty| matches!(ty, Variadic(_))) {
                                Variadic(Rc::new(VariadicType::Multi(remaining)))
                            } else {
                                Tuple(Rc::new(LuaTupleType::new(
                                    remaining,
                                    LuaTupleStatus::InferResolve,
                                )))
                            };
                            if !unify_call_bindings(model, &TplRef(tpl.clone()), &pack_ty, bindings)
                            {
                                return false;
                            }
                        }
                        // An empty pack leaves the next actual parameter for the suffix.
                        arg_index += consume;
                        continue;
                    }
                    let arg_ty = arg_params
                        .get(arg_index)
                        .and_then(|p| p.1.as_ref())
                        .unwrap_or(&Unknown);
                    if !unify_call_bindings(model, param_ty, arg_ty, bindings) {
                        return false;
                    }
                    arg_index += 1;
                }
                // When the actual function is the same generic function value (e.g.
                // `wrap(wrap, ...)`), the param return R... and actual return R... share the
                // same TplRefs. Structurally unifying directly would bind R to a recursive type
                // containing R itself; leave that to the later apply callback call to infer.
                let actual_generic_ids: HashSet<GenericTplId> = arg_fun
                    .get_generic_params()
                    .iter()
                    .map(|p| p.get_tpl_id())
                    .collect();
                if !actual_generic_ids.is_empty()
                    && (type_contains_any_tpl_id(param_fun.get_ret(), &actual_generic_ids)
                        || param_fun.get_params().iter().any(|(_, ty)| {
                            ty.as_ref()
                                .is_some_and(|t| type_contains_any_tpl_id(t, &actual_generic_ids))
                        }))
                {
                    true
                } else {
                    let arg_ret = resolve_function_ret_defaults(arg_fun.get_ret(), arg_fun);
                    if !param_fun.get_ret().contain_tpl() {
                        // Check every return row, filling missing results with nil.
                        model.type_check(&arg_ret, param_fun.get_ret())
                    } else {
                        unify_call_bindings(model, param_fun.get_ret(), &arg_ret, bindings)
                    }
                }
            } else if matches!(arg, Function) {
                // Erased `function` can be a fallback for any callback param.
                true
            } else {
                false
            }
        }
        Union(param_union) => {
            if let Union(arg_union) = arg {
                let mut pv = param_union.into_vec();
                let mut av = arg_union.into_vec();
                if pv.contains(&Nil) && av.contains(&Nil) {
                    pv.retain(|t| !matches!(t, Nil));
                    av.retain(|t| !matches!(t, Nil));
                }
                if pv.len() == av.len() {
                    for (p, a) in pv.iter().zip(av.iter()) {
                        if !unify_call_bindings(model, p, a, bindings) {
                            return false;
                        }
                    }
                    true
                } else if pv.len() == 1 {
                    av.iter()
                        .any(|a| unify_call_bindings(model, &pv[0], a, bindings))
                } else {
                    false
                }
            } else {
                let pv = param_union.into_vec();
                if matches!(arg, Function | DocFunction(_) | Signature(_)) {
                    pv.iter()
                        .any(|p| unify_call_bindings(model, p, arg, bindings))
                } else if let Some(str_tpl) = pv.iter().find(|p| matches!(p, StrTplRef(_))) {
                    // `` `T`|T ``: string literals prefer the template component, resolving "A"
                    // to a named type instead of widening through the ordinary TplRef to string.
                    if !unify_call_bindings(model, str_tpl, arg, bindings) {
                        pv.iter()
                            .any(|p| unify_call_bindings(model, p, arg, bindings))
                    } else {
                        true
                    }
                } else {
                    pv.iter().any(|p| {
                        let mut trial = bindings.clone();
                        if unify_call_bindings(model, p, arg, &mut trial) {
                            *bindings = trial;
                            true
                        } else {
                            false
                        }
                    })
                }
            }
        }
        SelfInfer => {
            matches!(
                arg,
                SelfInfer
                    | Ref(_)
                    | Def(_)
                    | Generic(_)
                    | Table
                    | TableConst(_)
                    | TableGeneric(_)
                    | Object(_)
                    | Intersection(_)
            ) || matches!(arg, Unknown | Any)
        }
        StrTplRef(str_tpl) => {
            let value = match arg {
                StringConst(s) | DocStringConst(s) => Some(format!(
                    "{}{}{}",
                    str_tpl.get_prefix(),
                    s.as_str(),
                    str_tpl.get_suffix()
                )),
                _ => None,
            };
            let Some(full_name) = value else {
                return false;
            };
            let type_id = model
                .analysis()
                .resolve_named_id(model.file_id(), &full_name);
            bindings.insert(str_tpl.get_tpl_id(), Ref(type_id));
            true
        }
        _ => {
            if matches!(arg, Unknown | Any)
                || (param == arg || primitive_accepts_const(param, arg))
                || (matches!(param, Function) && matches!(arg, DocFunction(_) | Signature(_)))
            {
                true
            } else {
                unify::unify_bindings(param, arg, bindings)
            }
        }
    }
}

pub(crate) fn score_param_match(
    model: &SemanticModel,
    param_ty: &LuaType,
    arg_ty: &LuaType,
) -> i32 {
    use LuaType::*;
    match (param_ty, arg_ty) {
        (DocFunction(_), DocFunction(_)) => 100,
        (TplRef(_), _) => 50,
        (Any, _) | (Unknown, _) => 0,
        (IntegerConst(a), IntegerConst(b)) if a == b => 200,
        (IntegerConst(a), DocIntegerConst(b)) if a == b => 200,
        (DocIntegerConst(a), IntegerConst(b)) if a == b => 200,
        (DocIntegerConst(a), DocIntegerConst(b)) if a == b => 200,
        (a, b) if a.same_integer_value(b) => 200,
        (StringConst(a), StringConst(b)) if a == b => 200,
        (StringConst(a), DocStringConst(b)) if a == b => 200,
        (DocStringConst(a), StringConst(b)) if a == b => 200,
        (DocStringConst(a), DocStringConst(b)) if a == b => 200,
        (Variadic(_), _) => 2,
        (a, b) if a == b => 80,
        // A compatible mask is more specific than integer. Prefer an exact
        // enum match, including through aliases, over a wider flag type.
        (Ref(_) | Def(_), _)
            if let Some(target) = model.display_flag_enum(param_ty)
                && let Some(source) = model.display_flag_enum(arg_ty) =>
        {
            if target.id == source.id {
                80
            } else {
                60
            }
        }
        _ => 20,
    }
}

pub(crate) fn variadic_base_type(ty: &LuaType) -> Option<LuaType> {
    match ty {
        LuaType::Variadic(variadic) => match variadic.as_ref() {
            VariadicType::Base(base) | VariadicType::Repeat(base) => Some(base.clone()),
            VariadicType::Multi(types) => types.first().cloned(),
        },
        _ => Some(ty.clone()),
    }
}

/// Whether the call return's bare `T` comes from a `---@param ... T...` variadic-sequence
/// generic. If so, when T is bound to a tuple, the function return should expand to that
/// tuple's multi-return slots.
fn is_variadic_tuple_return(fun: &LuaFunctionType, _ret: &LuaType) -> bool {
    let LuaType::TplRef(ret_tpl) = fun.get_ret() else {
        return false;
    };
    let ret_tpl_id = ret_tpl.get_tpl_id();
    fun.get_params().iter().any(|(name, ty)| {
        (name == "..." || matches!(ty, Some(LuaType::Variadic(_))))
            && matches!(
                ty,
                Some(LuaType::Variadic(variadic))
                    if matches!(
                        variadic.as_ref(),
                        VariadicType::Base(LuaType::TplRef(param_tpl))
                            if param_tpl.get_tpl_id() == ret_tpl_id
                    )
            )
    })
}

// ──────────────────────────────────────────────
// Convenience: compile + run
// ──────────────────────────────────────────────

/// Infer an expression (VM): compile -> interpret. Result = LuaType.
pub fn infer_expr_vm(model: &SemanticModel, expr_syntax: LuaSyntaxId) -> LuaType {
    let Some(tree) = model.syntax_tree() else {
        return LuaType::Unknown;
    };
    let root = tree.get_red_root();
    let Some(node) = expr_syntax.to_node_from_root(&root) else {
        return LuaType::Unknown;
    };
    let Some(expr) = LuaExpr::cast(node) else {
        return LuaType::Unknown;
    };
    infer_expr_node(model, expr)
}

/// Infer an already resolved expression without another walk from the syntax root.
pub(crate) fn infer_expr_node(model: &SemanticModel, expr: LuaExpr) -> LuaType {
    let mut code = Vec::new();
    compile(expr, model.file_id(), &mut code);
    code.push(Instr::Result);
    InferVm::new(model, &code).run()
}

/// Extract the callback function type from a param type, supporting `fun(...)` and unions
/// containing function components (`string | fun(...)`).
fn callback_fun_from_param(model: &SemanticModel, ty: &LuaType) -> Option<LuaFunctionType> {
    let ty = expand_alias_generic(model, ty);
    match ty {
        LuaType::DocFunction(fun) => Some(fun.as_ref().clone()),
        LuaType::Ref(id) | LuaType::Def(id)
            if model
                .type_def_of(&id)
                .and_then(|def| (def.kind == TypeDefKind::Alias).then_some(def))
                .and_then(|def| model.alias_target(&def))
                .is_some() =>
        {
            let def = model.type_def_of(&id)?;
            callback_fun_from_param(model, &model.alias_target(&def)?)
        }
        LuaType::Union(union) => union
            .into_vec()
            .iter()
            .find_map(|component| callback_fun_from_param(model, component)),
        _ => None,
    }
}

/// Closure param type: compile the "call that wraps this closure" and run it, then read the
/// param environment. This starts a fresh evaluation: from inside one, use `closure_param_in`.
pub fn closure_param_vm(
    model: &SemanticModel,
    closure_syntax: LuaSyntaxId,
    param_index: usize,
) -> LuaType {
    closure_param_in(model, closure_syntax, param_index, HashSet::new())
}

/// `closure_param_vm` inside an evaluation: `computing` carries over, as the wrapping call can
/// read the very member this parameter is being asked for. The nested run gets its own copy:
/// a guard covers what is being evaluated now, so what it adds ends with it.
fn closure_param_in(
    model: &SemanticModel,
    closure_syntax: LuaSyntaxId,
    param_index: usize,
    computing: HashSet<SemanticId>,
) -> LuaType {
    let Some(tree) = model.syntax_tree() else {
        return LuaType::Unknown;
    };
    let root = tree.get_red_root();
    let Some(node) = closure_syntax.to_node_from_root(&root) else {
        return LuaType::Unknown;
    };
    let Some(closure) = LuaClosureExpr::cast(node) else {
        return LuaType::Unknown;
    };
    if model.is_closure_return_in_progress(closure_syntax) {
        return LuaType::Unknown;
    }
    // Find the wrapping call.
    let Some(call_expr) = closure.ancestors::<LuaCallExpr>().next() else {
        return LuaType::Unknown;
    };
    let mut code = Vec::new();
    compile(LuaExpr::CallExpr(call_expr), model.file_id(), &mut code);
    code.push(Instr::Result);
    let mut vm = InferVm::new(model, &code);
    vm.computing = computing;
    let _ = vm.run();
    vm.closure_params
        .get(&(closure_syntax, param_index))
        .cloned()
        .unwrap_or(LuaType::Unknown)
}

// ──────────────────────────────────────────────
// Utilities
// ──────────────────────────────────────────────

fn primitive_lua_type(p: PrimitiveType) -> LuaType {
    match p {
        PrimitiveType::Nil => LuaType::Nil,
        PrimitiveType::Boolean => LuaType::Boolean,
        PrimitiveType::Integer => LuaType::Integer,
        PrimitiveType::Number => LuaType::Number,
        PrimitiveType::String => LuaType::String,
        PrimitiveType::Table => LuaType::Table,
        PrimitiveType::Function => LuaType::Function,
        PrimitiveType::EmptyObject => LuaType::Object(Rc::new(LuaObjectType::new_with_fields(
            Default::default(),
            Vec::new(),
        ))),
    }
}

/// Whether `ty` is a `TableConst` from an empty table literal.
fn is_empty_table_literal(model: &SemanticModel, ty: &LuaType) -> bool {
    let LuaType::TableConst(table) = ty else {
        return false;
    };
    model
        .members_of_owner(&SemanticId::member(table.file_id, table.value))
        .is_empty()
}

/// Whether the class or its inheritance chain has a non-nullable named field (an empty
/// table literal cannot be a valid value of that class).
fn class_has_required_named_field(model: &SemanticModel, def: &TypeDef) -> bool {
    fn collect(model: &SemanticModel, def: &TypeDef, visited: &mut Vec<SemanticId>) -> bool {
        if visited.contains(&def.id) {
            return false;
        }
        visited.push(def.id.clone());
        for member_ref in model.members_of_owner(&def.id).iter() {
            let Some(facts) = model.file_facts_of(member_ref.file_id) else {
                continue;
            };
            let Some(member) = facts.member_by_id(&member_ref.id) else {
                continue;
            };
            if member.index_key_syntax.is_none() && !member.is_nullable {
                return true;
            }
        }
        for super_def in model.base_type_defs(&def.type_decl_id()) {
            if collect(model, &super_def, visited) {
                return true;
            }
        }
        false
    }
    collect(model, def, &mut Vec::new())
}

/// Whether an empty table literal is already covered by `target`'s truthy type. Unlike
/// ordinary `type_check`, this decides by "can fields be omitted": only table types where all
/// named fields are optional accept `{}`.
fn empty_table_fully_covered_by(model: &SemanticModel, target: &LuaType) -> bool {
    match target {
        LuaType::Union(union) => union
            .into_vec()
            .iter()
            .all(|component| empty_table_fully_covered_by(model, component)),
        LuaType::Ref(id) | LuaType::Def(id) => {
            let Some(def) = model.type_def_of(id) else {
                return false;
            };
            match def.kind {
                TypeDefKind::Alias => model
                    .alias_target(&def)
                    .map(|target| empty_table_fully_covered_by(model, &target))
                    .unwrap_or(false),
                TypeDefKind::Class => !class_has_required_named_field(model, &def),
                TypeDefKind::Enum => false,
            }
        }
        LuaType::Object(object) => object
            .get_fields()
            .values()
            .all(|field_ty| field_ty.is_nullable()),
        LuaType::Table
        | LuaType::TableGeneric(_)
        | LuaType::Array(_)
        | LuaType::Tuple(_)
        | LuaType::Generic(_)
        | LuaType::Unknown
        | LuaType::Any => true,
        _ => false,
    }
}

/// Whether every component of `ty` is assignable to `target` (the source-union
/// "any member assignable" semantics does not apply).
fn type_fully_covered_by(model: &SemanticModel, ty: &LuaType, target: &LuaType) -> bool {
    // An empty table literal cannot be absorbed by any class/class union merely through the
    // permissive "table assignable to class" rule: when required fields are missing, `x or {}`
    // should add plain `table` to the result rather than incorrectly narrow to the class.
    if is_empty_table_literal(model, ty) {
        return empty_table_fully_covered_by(model, target);
    }
    // When the target is a literal constant, only the exact same constant covers it, so
    // `Boolean` is not treated as a subtype of `true`.
    if matches!(
        target,
        LuaType::BooleanConst(_)
            | LuaType::DocBooleanConst(_)
            | LuaType::StringConst(_)
            | LuaType::DocStringConst(_)
            | LuaType::IntegerConst(_)
            | LuaType::DocIntegerConst(_)
            | LuaType::FlagConst(..)
    ) {
        let same = |value: &LuaType| value == target || value.same_integer_value(target);
        return match ty {
            LuaType::Union(union) => union.iter().all(same),
            other => same(other),
        };
    }

    match ty {
        LuaType::Union(union) => union
            .into_vec()
            .iter()
            .all(|component| model.type_check(component, target)),
        other => model.type_check(other, target),
    }
}

/// Split `a and b` / `a or b` into truthy/falsy components.
fn truthy_components(ty: &LuaType) -> Vec<LuaType> {
    match ty {
        LuaType::Union(union) => union
            .into_vec()
            .into_iter()
            .flat_map(|t| truthy_components(&t))
            .collect(),
        LuaType::Boolean => vec![LuaType::BooleanConst(true)],
        LuaType::BooleanConst(b) => {
            if *b {
                vec![ty.clone()]
            } else {
                Vec::new()
            }
        }
        LuaType::DocBooleanConst(b) => {
            if *b {
                vec![ty.clone()]
            } else {
                Vec::new()
            }
        }
        LuaType::Nil => Vec::new(),
        LuaType::Unknown | LuaType::Any => vec![ty.clone()],
        other => vec![other.clone()],
    }
}

fn falsy_components(ty: &LuaType) -> Vec<LuaType> {
    match ty {
        LuaType::Union(union) => union
            .into_vec()
            .into_iter()
            .flat_map(|t| falsy_components(&t))
            .collect(),
        LuaType::Boolean => vec![LuaType::BooleanConst(false)],
        LuaType::BooleanConst(b) => {
            if *b {
                Vec::new()
            } else {
                vec![ty.clone()]
            }
        }
        LuaType::DocBooleanConst(b) => {
            if *b {
                Vec::new()
            } else {
                vec![ty.clone()]
            }
        }
        LuaType::Nil => vec![ty.clone()],
        LuaType::Unknown | LuaType::Any => vec![ty.clone()],
        _ => Vec::new(),
    }
}

pub(crate) fn binary_type(
    model: &SemanticModel,
    op: BinaryOperator,
    left: &LuaType,
    right: &LuaType,
    operands: Option<(LuaSyntaxId, LuaSyntaxId)>,
) -> LuaType {
    use BinaryOperator::*;
    // Operator-overload dispatch: check the left operand first, then the right operand.
    if let Some(name) = binary_operator_name(op) {
        if let Some(ty) = model.operator_type(name, left) {
            return ty;
        }
        if let Some(ty) = model.operator_type(name, right) {
            return ty;
        }
    }
    // The old path treats RHS array tables in `x and { 'a' }` as tuples.
    let right = if matches!(op, OpAnd | OpOr) {
        table_literal_as_tuple(model, right).unwrap_or_else(|| right.clone())
    } else {
        right.clone()
    };
    match op {
        // Short-circuit evaluation: `a and b` = falsy(a) | b; `a or b` = truthy(a) | b.
        OpAnd => {
            if matches!(left, LuaType::Unknown) {
                LuaType::Nil
            } else if left.is_always_falsy() {
                left.clone()
            } else if left.is_always_truthy() {
                right.clone()
            } else {
                let mut types = falsy_components(left);
                types.push(right.clone());
                LuaType::from_vec(types)
            }
        }
        OpOr => {
            if left.is_always_truthy() {
                left.clone()
            } else if left.is_always_falsy() {
                right.clone()
            } else {
                let left_truthy = LuaType::from_vec(truthy_components(left));
                // `x or y`: if y is already covered by x (or its truthy part), narrow directly
                // to x's truthy part. Enum/class types `T? or T.A` also narrow to T directly,
                // avoiding false positives from unioning enum member literals.
                let right_is_enum_literal =
                    matches!(
                        &right,
                        LuaType::Integer
                            | LuaType::Number
                            | LuaType::String
                            | LuaType::IntegerConst(_)
                            | LuaType::DocIntegerConst(_)
                            | LuaType::StringConst(_)
                            | LuaType::DocStringConst(_)
                    ) && matches!(left_truthy, LuaType::Ref(_) | LuaType::Def(_))
                        && model.display_flag_enum(&left_truthy).is_none();
                if type_fully_covered_by(model, &right, &left_truthy) || right_is_enum_literal {
                    left_truthy
                } else {
                    let mut types = truthy_components(left);
                    types.push(right.clone());
                    LuaType::from_vec(types)
                }
            }
        }
        OpBOr | OpBAnd | OpBXor | OpShl | OpShr
            if model.display_flag_enum(left).is_some()
                || model.display_flag_enum(&right).is_some() =>
        {
            let operand = |ty: &LuaType, id: Option<LuaSyntaxId>| {
                if !matches!(
                    ty,
                    LuaType::FlagConst(..) | LuaType::Ref(_) | LuaType::Def(_)
                ) && let Some(expr) = id
                    .and_then(|id| id.to_node(model.syntax_tree()?))
                    .and_then(LuaExpr::cast)
                {
                    model.mask_operand(&expr, ty.clone())
                } else {
                    ty.clone()
                }
            };
            let left = &operand(left, operands.map(|pair| pair.0));
            let right = operand(&right, operands.map(|pair| pair.1));
            let integer =
                |ty: &LuaType| ty.as_integral_value().is_some() || integer_operand(model, ty);
            if !integer(left) || !integer(&right) {
                return LuaType::Unknown;
            }
            let value = left
                .as_integral_value()
                .zip(right.as_integral_value())
                .and_then(|(a, b)| semantic_model::flags::bitwise(op, a, b));
            if matches!(op, OpBOr | OpBAnd | OpBXor)
                && let Some(flags) = model.bitwise_flag_mask(op, left, &right)
            {
                return match value {
                    Some(n) => LuaType::FlagConst(flags.id.clone(), n),
                    None => LuaType::Ref(flags.id.clone()),
                };
            }
            value.map(LuaType::IntegerConst).unwrap_or(LuaType::Integer)
        }
        OpConcat => LuaType::String,
        OpLt | OpLe | OpGt | OpGe | OpEq | OpNe => {
            // A flag local can change before the next iteration. Its initializer
            // alone cannot prove that a loop condition is constant.
            if (matches!(left, LuaType::FlagConst(..)) || matches!(right, LuaType::FlagConst(..)))
                && model
                    .flow_tree()
                    .is_some_and(|tree| tree.has_complex_control())
            {
                return LuaType::Boolean;
            }
            // Integer-const comparison folding: `1 < 2` stays BooleanConst (consistent with
            // the old path).
            if let (Some(left_i), Some(right_i)) =
                (left.as_integer_const(), right.as_integer_const())
            {
                let result = match op {
                    OpLt => left_i < right_i,
                    OpLe => left_i <= right_i,
                    OpGt => left_i > right_i,
                    OpGe => left_i >= right_i,
                    OpEq => left_i == right_i,
                    OpNe => left_i != right_i,
                    _ => false,
                };
                return LuaType::BooleanConst(result);
            }
            LuaType::Boolean
        }
        OpAdd | OpSub | OpMul => {
            // When `any` participates in arithmetic, the result stays `any` (TS any
            // propagation semantics); do not silently degrade `a.anyField / 100 * b.anyField`
            // to Number.
            if left.is_any() || right.is_any() {
                return LuaType::Any;
            }
            // Integer-const folding: `1 + 1` stays IntegerConst (consistent with deep-chain
            // tests and the old path).
            if let (Some(left_i), Some(right_i)) =
                (left.as_integer_const(), right.as_integer_const())
            {
                let value = semantic_db::types::checked_integer_arithmetic(op, left_i, right_i);
                return value.map(LuaType::IntegerConst).unwrap_or(LuaType::Number);
            }
            // Addition like `integer + 1` (one side is the integer base type, the other is an
            // integer literal) still stays integer.
            if integer_operand(model, left) && integer_operand(model, &right) {
                LuaType::Integer
            } else {
                LuaType::Number
            }
        }
        OpDiv | OpIDiv | OpMod | OpPow => {
            if left.is_any() || right.is_any() {
                LuaType::Any
            } else if matches!(op, OpDiv)
                && let (Some(left), Some(right)) =
                    (left.as_integer_const(), right.as_integer_const())
                && right != 0
            {
                // Lua `/` converts both operands to floating-point before division.
                semantic_db::types::checked_integer_arithmetic(op, left, right)
                    .map(LuaType::IntegerConst)
                    .unwrap_or(LuaType::Number)
            } else if matches!(op, OpIDiv | OpMod)
                && integer_operand(model, left)
                && integer_operand(model, &right)
            {
                LuaType::Integer
            } else {
                LuaType::Number
            }
        }
        _ => LuaType::Unknown,
    }
}

/// In short-circuit logical expressions, if the left/right side is a nullable field
/// (`@field x? T`), add nil back. This logic only applies on the short-circuit evaluation
/// path, avoiding breaking existing narrowing tests after globally changing member base types.
fn logical_left_nullable_extra(model: &SemanticModel, syntax: LuaSyntaxId) -> Option<LuaType> {
    let tree = model.syntax_tree()?;
    let node = syntax.to_node_from_root(&tree.get_red_root())?;
    let LuaExpr::IndexExpr(index_expr) = LuaExpr::cast(node)? else {
        return None;
    };
    let resolved = model.resolve_member(&index_expr)?;
    let member_id = resolved.member_id?;
    let member_file = match &member_id {
        SemanticId::Member(key) => key.file_id,
        _ => model.file_id(),
    };
    let facts = model.file_facts_of(member_file)?;
    let member = facts.member_by_id(&member_id)?;
    member.is_nullable.then_some(LuaType::Nil)
}

/// Simple dense array table literal -> tuple (old path's `{ 'a' }` semantics in
/// short-circuit expressions).
fn table_literal_as_tuple(model: &SemanticModel, ty: &LuaType) -> Option<LuaType> {
    let LuaType::TableConst(table) = ty else {
        return None;
    };
    let owner = SemanticId::member(table.file_id, table.value);
    let member_refs = model.members_of_owner(&owner);
    if member_refs.is_empty() {
        return None;
    }
    let mut entries = Vec::with_capacity(member_refs.len());
    for member_ref in member_refs.iter() {
        let facts = model.file_facts_of(member_ref.file_id)?;
        let member = facts.member_by_id(&member_ref.id)?;
        let LuaMemberKey::Integer(key) = member.key else {
            return None;
        };
        if key <= 0 {
            return None;
        }
        let value_syntax = member.value_syntax?;
        entries.push((key, model.type_of_expr(value_syntax)));
    }
    entries.sort_by_key(|(key, _)| *key);
    if entries
        .iter()
        .enumerate()
        .any(|(index, (key, _))| *key != index as i64 + 1)
    {
        return None;
    }
    Some(LuaType::Tuple(Rc::new(LuaTupleType::new(
        entries.into_iter().map(|(_, ty)| ty).collect(),
        LuaTupleStatus::InferResolve,
    ))))
}

/// Reassign a function type's own generics from `GenericTplId::Type` to
/// `GenericTplId::Func`, avoiding ID conflicts with outer function generics (still `Type`) in
/// the same `TplBindings`, thereby implementing `fun<T>`'s internal T shadowing an outer
/// `---@generic T`.
pub(crate) fn reassign_function_generics_to_func_ids(fun: LuaFunctionType) -> LuaFunctionType {
    let old_generics = fun.get_generic_params().to_vec();
    if old_generics.is_empty() {
        return fun;
    }
    let func_generics: Vec<GenericTpl> = old_generics
        .iter()
        .enumerate()
        .map(|(index, old)| {
            let param = old.get_param();
            GenericTpl::new(
                GenericTplId::Func(index as u32),
                param.name.clone(),
                param.constraint.clone(),
                param.default.clone(),
                param.is_const,
                param.attributes.clone(),
            )
        })
        .collect();
    let params = fun
        .get_params()
        .iter()
        .map(|(name, ty)| {
            (
                name.clone(),
                ty.as_ref()
                    .map(|t| bind_signature_generics(t, &func_generics)),
            )
        })
        .collect();
    let ret = bind_signature_generics(fun.get_ret(), &func_generics);
    LuaFunctionType::new(
        fun.get_async_state(),
        fun.is_colon_define(),
        fun.is_variadic(),
        params,
        ret,
        Some(func_generics),
    )
}

/// Restore generic refs projected as `Ref("T")` in signature docs back to TplRef
/// (recursively through Object structures).
pub(crate) fn bind_signature_generics(ty: &LuaType, generics: &[GenericTpl]) -> LuaType {
    match ty {
        // Conditional `infer` references already have their own scope.
        LuaType::TplRef(tpl) if tpl.get_tpl_id().is_conditional_infer() => ty.clone(),
        LuaType::TplRef(tpl) => {
            if let Some(generic) = generics.iter().find(|generic| {
                generic.get_tpl_id() == tpl.get_tpl_id() || generic.get_name() == tpl.get_name()
            }) {
                LuaType::TplRef(Rc::new(generic.clone()))
            } else {
                ty.clone()
            }
        }
        LuaType::Ref(id) | LuaType::Def(id) => {
            let name = id.get_name();
            if let Some(generic) = generics.iter().find(|generic| generic.get_name() == name) {
                return LuaType::TplRef(Rc::new(generic.clone()));
            }
            ty.clone()
        }
        LuaType::Call(call) => LuaType::Call(Rc::new(LuaAliasCallType::new(
            call.get_call_kind(),
            call.get_operands()
                .iter()
                .map(|t| bind_signature_generics(t, generics))
                .collect(),
        ))),
        LuaType::Mapped(mapped) => {
            let key = GenericTpl::new(
                mapped.param.0,
                mapped.param.1.name.clone(),
                mapped
                    .param
                    .1
                    .constraint
                    .as_ref()
                    .map(|ty| bind_signature_generics(ty, generics)),
                mapped
                    .param
                    .1
                    .default
                    .as_ref()
                    .map(|ty| bind_signature_generics(ty, generics)),
                mapped.param.1.is_const,
                mapped.param.1.attributes.clone(),
            );
            // The mapped key shadows an outer name only in the value type.
            let mut scoped = generics.to_vec();
            scoped.retain(|generic| generic.get_name() != key.get_name());
            scoped.push(key.clone());
            LuaType::Mapped(Rc::new(LuaMappedType::new(
                (key.get_tpl_id(), key.get_param().clone()),
                bind_signature_generics(&mapped.value, &scoped),
                mapped.is_readonly,
                mapped.is_optional,
            )))
        }
        LuaType::Generic(generic) => LuaType::Generic(Rc::new(LuaGenericType::new(
            generic.get_base_type_id(),
            generic
                .get_params()
                .iter()
                .map(|t| bind_signature_generics(t, generics))
                .collect(),
        ))),
        LuaType::Conditional(conditional) => {
            LuaType::Conditional(Rc::new(LuaConditionalType::new(
                bind_signature_generics(conditional.get_checked_type(), generics),
                bind_signature_generics(conditional.get_extends_type(), generics),
                bind_signature_generics(conditional.get_true_type(), generics),
                bind_signature_generics(conditional.get_false_type(), generics),
                conditional.get_infer_params().to_vec(),
                conditional.has_new,
            )))
        }
        LuaType::TableGeneric(generic) => LuaType::TableGeneric(Rc::new(
            generic
                .iter()
                .map(|t| bind_signature_generics(t, generics))
                .collect(),
        )),
        LuaType::Intersection(intersection) => {
            LuaType::Intersection(Rc::new(LuaIntersectionType::new(
                intersection
                    .get_types()
                    .iter()
                    .map(|t| bind_signature_generics(t, generics))
                    .collect(),
            )))
        }
        LuaType::Object(object) => {
            let fields = object
                .get_fields()
                .iter()
                .map(|(key, value)| (key.clone(), bind_signature_generics(value, generics)))
                .collect();
            LuaType::Object(Rc::new(LuaObjectType::new_with_fields(
                fields,
                object
                    .get_index_access()
                    .iter()
                    .map(|(key, value)| {
                        (
                            bind_signature_generics(key, generics),
                            bind_signature_generics(value, generics),
                        )
                    })
                    .collect(),
            )))
        }
        LuaType::Union(union) => LuaType::union(
            union
                .iter()
                .map(|component| bind_signature_generics(component, generics)),
        ),
        LuaType::Array(array) => LuaType::Array(Rc::new(LuaArrayType::from_base_type(
            bind_signature_generics(array.get_base(), generics),
        ))),
        LuaType::Tuple(tuple) => LuaType::Tuple(Rc::new(LuaTupleType::new(
            tuple
                .get_types()
                .iter()
                .map(|ty| bind_signature_generics(ty, generics))
                .collect(),
            tuple.status,
        ))),
        LuaType::Variadic(variadic) => {
            let resolved = match variadic.as_ref() {
                VariadicType::Base(base) => {
                    VariadicType::Base(bind_signature_generics(base, generics))
                }
                VariadicType::Repeat(base) => {
                    VariadicType::Repeat(bind_signature_generics(base, generics))
                }
                VariadicType::Multi(types) => VariadicType::Multi(
                    types
                        .iter()
                        .map(|component| bind_signature_generics(component, generics))
                        .collect(),
                ),
            };
            LuaType::Variadic(Rc::new(resolved))
        }
        LuaType::DocFunction(fun) => {
            // Function types with their own generic declarations (internal IDs are Func(...))
            // have their own generic scope; outer generics must not be substituted inside them.
            // Only function types inheriting the outer context (Type IDs) continue substituting.
            if fun
                .get_generic_params()
                .iter()
                .any(|param| param.get_tpl_id().is_func())
            {
                return LuaType::DocFunction(fun.clone());
            }
            let params = fun
                .get_params()
                .iter()
                .map(|(name, ty)| {
                    (
                        name.clone(),
                        ty.as_ref().map(|t| bind_signature_generics(t, generics)),
                    )
                })
                .collect();
            let ret = bind_signature_generics(fun.get_ret(), generics);
            LuaType::DocFunction(Rc::new(LuaFunctionType::new(
                fun.get_async_state(),
                fun.is_colon_define(),
                fun.is_variadic(),
                params,
                ret,
                Some(fun.get_generic_params().to_vec()),
            )))
        }
        _ => ty.clone(),
    }
}

/// Whether an arithmetic operand yields an integer. A nil member does not count: arithmetic on nil
/// raises, so `integer? - 1` that yields a value yields an integer (`need-check-nil` reports the nil).
fn integer_operand(model: &SemanticModel, ty: &LuaType) -> bool {
    let is_integer = |ty: &LuaType| ty.is_integer() || model.display_flag_enum(ty).is_some();
    match ty {
        LuaType::Union(union) => {
            let mut values = union.iter().filter(|ty| !ty.is_nil()).peekable();
            values.peek().is_some() && values.all(is_integer)
        }
        _ => is_integer(ty),
    }
}

fn is_enum_like_dynamic_key(model: &SemanticModel, ty: &LuaType) -> bool {
    let (LuaType::Ref(id) | LuaType::Def(id)) = ty else {
        return false;
    };
    let Some(def) = model.type_def_of(id) else {
        return false;
    };
    matches!(def.kind, TypeDefKind::Enum)
}

/// Unary operation (including operator overloads unm/len).
pub(crate) fn unary_type(
    model: &SemanticModel,
    op: emmylua_parser::UnaryOperator,
    operand: &LuaType,
) -> LuaType {
    use emmylua_parser::UnaryOperator::*;
    if op == OpLen {
        return length_type(model, operand).unwrap_or_else(|| raised_on_nil(operand));
    }
    if op == OpBNot
        && let Some(flags) = model.display_flag_enum(operand)
    {
        if let Some(value) = operand.as_integral_value() {
            return LuaType::IntegerConst(!value);
        }
        // A complement sets every bit outside a partial mask. It can still
        // be used as the right-hand operand of a clearing operation.
        if flags.mask != -1 {
            return LuaType::Integer;
        }
    }
    if op == OpUnm {
        if let Some(ty) = model.operator_type("unm", operand) {
            return ty;
        }
        match operand {
            LuaType::FlagConst(_, n) => return LuaType::IntegerConst(n.wrapping_neg()),
            LuaType::IntegerConst(value) | LuaType::DocIntegerConst(value) => {
                return value
                    .checked_neg()
                    .map(LuaType::IntegerConst)
                    .unwrap_or(LuaType::Number);
            }
            LuaType::FloatConst(value) => return LuaType::FloatConst(-value),
            _ if model.display_flag_enum(operand).is_some() => return LuaType::Integer,
            _ => {}
        }
        return raised_on_nil(operand);
    }
    operand.clone()
}

/// The operand of `#` or `-` where the result is not resolved further. Both raise on nil, so a
/// result is never nil (`need-check-nil` reports the operand, undefined-field a missing member):
/// a nullable union loses its nil, a bare nil leaves nothing known.
fn raised_on_nil(operand: &LuaType) -> LuaType {
    match operand {
        LuaType::Union(_) | LuaType::Nil if operand.is_nullable() => {
            remove_nil_from_type(operand.clone())
        }
        _ => operand.clone(),
    }
}

/// Resolve only the outer operand shape. Expanding array elements or restarting
/// the recursive alias evaluator here can lose flow bounds or grow aliases forever.
fn length_type(model: &SemanticModel, operand: &LuaType) -> Option<LuaType> {
    let operand = semantic_model::type_eval::expand_alias_branches(model, operand)?;
    let mut pending = vec![operand];
    let mut results = Vec::new();
    while let Some(ty) = pending.pop() {
        if let LuaType::Union(union) = ty {
            pending.extend(union.iter().cloned());
        } else if ty.is_nil() {
            // `#nil` raises: a nullable operand's length is the length of the rest (need-check-nil reports it).
        } else if ty.is_table() || ty.is_object() || ty.is_string() {
            results.push(LuaType::Integer);
        } else {
            results.push(model.operator_type("len", &ty)?);
        }
    }
    (!results.is_empty()).then(|| LuaType::from_vec(results))
}

/// Binary operator -> `@operator` name.
fn binary_operator_name(op: BinaryOperator) -> Option<&'static str> {
    use BinaryOperator::*;
    Some(match op {
        OpAdd => "add",
        OpSub => "sub",
        OpMul => "mul",
        OpDiv => "div",
        OpMod => "mod",
        OpPow => "pow",
        OpConcat => "concat",
        OpEq => "eq",
        OpLt => "lt",
        OpLe => "le",
        _ => return None,
    })
}

/// Remove nil from a type (for `StringConst` / `DocStringConst` extractions).
fn remove_nil_from_type(ty: LuaType) -> LuaType {
    match ty {
        LuaType::Union(union) => {
            let types = union
                .into_vec()
                .into_iter()
                .filter(|t| !matches!(t, LuaType::Nil))
                .collect::<Vec<_>>();
            LuaType::from_vec(types)
        }
        LuaType::Nil => LuaType::Unknown,
        LuaType::Variadic(variadic) => match variadic.as_ref() {
            VariadicType::Multi(types) => {
                let mut new_types = types.clone();
                if let Some(first) = new_types.first_mut() {
                    *first = remove_nil_from_type(first.clone());
                }
                LuaType::Variadic(Rc::new(VariadicType::Multi(new_types)))
            }
            VariadicType::Base(base) => LuaType::Variadic(Rc::new(VariadicType::Base(
                remove_nil_from_type(base.clone()),
            ))),
            VariadicType::Repeat(base) => LuaType::Variadic(Rc::new(VariadicType::Repeat(
                remove_nil_from_type(base.clone()),
            ))),
        },
        _ => ty,
    }
}

/// Remove `false` from a type (for `assert`): a successful assert guarantees
/// that the value is neither nil nor false.
fn remove_false_from_type(ty: LuaType) -> LuaType {
    match ty {
        LuaType::Boolean => LuaType::BooleanConst(true),
        LuaType::BooleanConst(false) | LuaType::DocBooleanConst(false) => LuaType::Never,
        LuaType::Union(union) => {
            let types = union
                .into_vec()
                .into_iter()
                .filter_map(|ty| match ty {
                    LuaType::Boolean => Some(LuaType::BooleanConst(true)),
                    LuaType::BooleanConst(false) | LuaType::DocBooleanConst(false) => None,
                    other => Some(other),
                })
                .collect::<Vec<_>>();
            LuaType::union(types)
        }
        // Mirror `remove_nil_from_type`: for `assert(f())` the first value of a
        // multi-return is the one whose falsy result aborts the call.
        LuaType::Variadic(variadic) => match variadic.as_ref() {
            VariadicType::Multi(types) => {
                let mut new_types = types.clone();
                if let Some(first) = new_types.first_mut() {
                    *first = remove_false_from_type(first.clone());
                }
                LuaType::Variadic(Rc::new(VariadicType::Multi(new_types)))
            }
            VariadicType::Base(base) => LuaType::Variadic(Rc::new(VariadicType::Base(
                remove_false_from_type(base.clone()),
            ))),
            VariadicType::Repeat(base) => LuaType::Variadic(Rc::new(VariadicType::Repeat(
                remove_false_from_type(base.clone()),
            ))),
        },
        _ => ty,
    }
}

fn string_const_of(ty: &LuaType) -> Option<String> {
    match ty {
        LuaType::StringConst(s) | LuaType::DocStringConst(s) => Some(s.as_ref().to_string()),
        _ => None,
    }
}

fn merge(a: LuaType, b: LuaType) -> LuaType {
    if a == b {
        return a;
    }
    let mut types = Vec::new();
    match &a {
        LuaType::Union(union) => types.extend(union.iter().cloned()),
        _ => types.push(a),
    }
    match &b {
        LuaType::Union(union) => types.extend(union.iter().cloned()),
        _ => types.push(b),
    }
    LuaType::union(types)
}

#[cfg(test)]
mod generic_superclass_lookup_tests {
    use super::*;
    use crate::VirtualWorkspace;

    use crate::semantic_model::cache::TypeEvaluationScope;

    // Pre-charge a fresh scope by exact node count, leaving the requested budget.
    fn leave_work(evaluation: &TypeEvaluationScope<'_>, remaining: usize) {
        const CHUNK_NODES: usize = 1024;
        let padding = LuaType::Tuple(Rc::new(LuaTupleType::new(
            vec![LuaType::Integer; CHUNK_NODES - 1],
            LuaTupleStatus::DocResolve,
        )));
        let precharge = TypeEvaluationScope::MAX_TYPE_VISITS
            .checked_sub(remaining)
            .unwrap();
        for _ in 0..precharge / CHUNK_NODES {
            assert!(evaluation.visit(&padding));
        }
        for _ in 0..precharge % CHUNK_NODES {
            assert!(evaluation.visit(&LuaType::Integer));
        }
    }

    #[test]
    fn generic_superclass_lookup_charges_intersection_expansion() {
        let mut ws = VirtualWorkspace::new();
        let bases = vec!["Leaf"; 64].join(" & ");
        let file = ws.def(&format!("---@class Leaf\n---@class Root: {bases}"));
        let model = ws.analysis.semantic_model(file);
        let root = LuaTypeDeclId::global("Root");
        let bases = model.base_types(&root);
        assert!(matches!(bases.first(), Some(LuaType::Intersection(_))));
        let evaluation = TypeEvaluationScope::new(&model.cache).unwrap();
        leave_work(&evaluation, 16);
        let revision = model.cache.borrow().revision();
        assert!(
            super_generic_type(
                &model,
                &LuaType::Ref(root),
                &LuaTypeDeclId::global("Missing")
            )
            .is_none()
        );
        assert!(!model.type_evaluation_errors().is_empty());
        assert!(!model.cache.borrow().is_complete(revision));
    }

    #[test]
    fn generic_superclass_lookup_skips_repeated_intersections_before_charging() {
        let mut ws = VirtualWorkspace::new();
        let bases = vec!["Left & Right"; 32].join(", ");
        let file = ws.def(&format!("---@class Left\n---@class Right\n---@class Parent<T>\n---@class Root: {bases}, Parent<integer>"));
        let model = ws.analysis.semantic_model(file);
        let root = LuaTypeDeclId::global("Root");
        let bases = model.base_types(&root);
        assert!(matches!(bases.first(), Some(LuaType::Intersection(_))));
        let evaluation = TypeEvaluationScope::new(&model.cache).unwrap();
        leave_work(&evaluation, 16);
        let parent = LuaTypeDeclId::global("Parent");
        assert_eq!(
            super_generic_type(&model, &LuaType::Ref(root), &parent),
            Some(LuaType::Generic(Rc::new(LuaGenericType::new(
                parent,
                vec![LuaType::Integer]
            ))))
        );
        assert!(model.type_evaluation_errors().is_empty());
    }

    #[test]
    fn generic_superclass_lookup_unsupported_roots_do_not_enter_evaluation() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def("---@class Parent<T>");
        let model = ws.analysis.semantic_model(file);
        let scopes = (0..TypeEvaluationScope::MAX_EVALUATION_DEPTH)
            .map(|_| TypeEvaluationScope::new(&model.cache).unwrap())
            .collect::<Vec<_>>();
        assert!(
            super_generic_type(&model, &LuaType::Integer, &LuaTypeDeclId::global("Parent"))
                .is_none()
        );
        assert!(model.type_evaluation_errors().is_empty());
        drop(scopes);
    }

    #[test]
    fn generic_superclass_lookup_queued_match_after_exhaustion_is_provisional() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def("---@class Parent<T>\n---@class Grow<T>: Grow<T[]>, Parent<T>");
        let model = ws.analysis.semantic_model(file);
        let grow = LuaTypeDeclId::global("Grow");
        model.base_types(&grow);
        let evaluation = TypeEvaluationScope::new(&model.cache).unwrap();
        leave_work(&evaluation, 128);
        let revision = model.cache.borrow().revision();
        let argument = LuaType::Generic(Rc::new(LuaGenericType::new(grow, vec![LuaType::Integer])));
        let parent = LuaTypeDeclId::global("Parent");
        let Some(LuaType::Generic(result)) = super_generic_type(&model, &argument, &parent) else {
            panic!("queued parent");
        };
        assert_eq!(result.get_base_type_id(), parent);
        assert_ne!(result.get_params().as_slice(), &[LuaType::Integer]);
        assert!(!model.type_evaluation_errors().is_empty());
        assert!(!model.cache.borrow().is_complete(revision));
    }

    #[test]
    #[ntest::timeout(10000)]
    fn generic_superclass_lookup_shares_completed_diamond_subgraphs() {
        let mut definitions = String::from(
            "---@class Parent<T>\n---@class Via<T>: T\n---@class Root: Node0, Via<Parent<integer>>\n",
        );
        for level in 0..20 {
            let next = level + 1;
            definitions.push_str(&format!(
                "---@class Node{level}: Left{level}, Right{level}\n---@class Left{level}: Node{next}\n---@class Right{level}: Node{next}\n"
            ));
        }
        definitions.push_str("---@class Node20\n");
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(&definitions);
        let model = ws.analysis.semantic_model(file);
        let parent_id = LuaTypeDeclId::global("Parent");
        assert_eq!(
            super_generic_type(
                &model,
                &LuaType::Ref(LuaTypeDeclId::global("Root")),
                &parent_id,
            ),
            Some(LuaType::Generic(Rc::new(LuaGenericType::new(
                parent_id,
                vec![LuaType::Integer],
            ))))
        );
        assert!(model.type_evaluation_errors().is_empty());
    }

    #[test]
    fn generic_superclass_lookup_does_not_charge_completed_instances_twice() {
        use crate::semantic_model::cache::TypeEvaluationScope;

        const ARGUMENT_WIDTH: usize = 700;
        const CHUNK_NODES: usize = 1024;
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(
            "---@class Parent<T>\n---@class Via<T>: T\n---@class Loop<T>: Loop<T>\n---@class Root<T>: Loop<T>, Via<Parent<integer>>",
        );
        let model = ws.analysis.semantic_model(file);
        let argument = LuaType::Generic(Rc::new(LuaGenericType::new(
            LuaTypeDeclId::global("Root"),
            vec![LuaType::Tuple(Rc::new(LuaTupleType::new(
                vec![LuaType::Integer; ARGUMENT_WIDTH],
                LuaTupleStatus::DocResolve,
            )))],
        )));
        let evaluation = TypeEvaluationScope::new(&model.cache).expect("fresh evaluation");
        let padding = LuaType::Tuple(Rc::new(LuaTupleType::new(
            vec![LuaType::Integer; CHUNK_NODES - 1],
            LuaTupleStatus::DocResolve,
        )));
        // Root<T> and Loop<T> each cost a generic root, a tuple and its children.
        // Reserve two distinct instances plus 25% for the small remaining projection,
        // but not enough for charging the repeated Loop<T> a third time.
        let instance_nodes = ARGUMENT_WIDTH + 2;
        let remaining = 2 * instance_nodes + instance_nodes / 4;
        let precharge = TypeEvaluationScope::MAX_TYPE_VISITS
            .checked_sub(remaining)
            .expect("work budget must accommodate the regression fixture");
        for _ in 0..precharge / CHUNK_NODES {
            assert!(evaluation.visit(&padding));
        }
        for _ in 0..precharge % CHUNK_NODES {
            assert!(evaluation.visit(&LuaType::Integer));
        }
        let parent_id = LuaTypeDeclId::global("Parent");
        assert_eq!(
            super_generic_type(&model, &argument, &parent_id),
            Some(LuaType::Generic(Rc::new(LuaGenericType::new(
                parent_id,
                vec![LuaType::Integer],
            ))))
        );
        assert!(model.type_evaluation_errors().is_empty());
    }

    #[test]
    fn generic_superclass_lookup_preserves_lateral_projection() {
        for initial in [LuaType::String, LuaType::Integer] {
            let mut ws = VirtualWorkspace::new();
            let file = ws.def(
                "---@class Parent<T>\n\n---@class A<T>: T, B\n\n---@class B: A<Parent<integer>>",
            );
            let model = ws.analysis.semantic_model(file);
            let parent_id = LuaTypeDeclId::global("Parent");
            let argument = LuaType::Generic(Rc::new(LuaGenericType::new(
                LuaTypeDeclId::global("A"),
                vec![initial],
            )));
            assert_eq!(
                super_generic_type(&model, &argument, &parent_id),
                Some(LuaType::Generic(Rc::new(LuaGenericType::new(
                    parent_id,
                    vec![LuaType::Integer],
                ))))
            );
        }
    }

    #[test]
    fn generic_superclass_lookup_preserves_lateral_call_return() {
        for initial in ["string", "integer"] {
            let mut ws = VirtualWorkspace::new();
            ws.def(&format!(
                r#"
---@class Parent<T>
---@class A<T>: T, B
---@class B: A<Parent<integer>>
---@generic T
---@param arg Parent<T>
---@return T
local function unwrap(arg) end
---@type A<{initial}>
local arg
result = unwrap(arg)
"#,
            ));
            assert_eq!(ws.expr_ty("result"), LuaType::Integer, "{initial}");
        }
    }

    #[test]
    fn generic_superclass_lookup_preserves_wrapped_lateral_call_return() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
---@class Parent<T>
---@class Wrap<T>: T
---@class A<T>: T, B
---@class B: A<Wrap<Parent<integer>>>
---@generic T
---@param arg Parent<T>
---@return T
local function unwrap(arg) end
---@type A<string>
local arg
result = unwrap(arg)
"#,
        );
        assert_eq!(ws.expr_ty("result"), LuaType::Integer);
    }

    #[test]
    #[ntest::timeout(10000)]
    fn generic_superclass_lookup_bounds_expanding_parameters() {
        for definition in [
            "---@class A<T>: A<A<T>>",
            "---@class A<T>: A<Wrap<T>>\n\n---@class Wrap<T>",
            "---@class A<T>: A<Pair<T, T>>\n\n---@class Pair<K, V>",
            "---@class A<T>: A<T[]>",
        ] {
            let mut ws = VirtualWorkspace::new();
            let file = ws.def(&format!(
                "{definition}\n\n---@class Parent<T>\n\n---@class Child: Parent<string>"
            ));
            let model = ws.analysis.semantic_model(file);
            let argument = LuaType::Generic(Rc::new(LuaGenericType::new(
                LuaTypeDeclId::global("A"),
                vec![LuaType::Integer],
            )));
            assert!(
                super_generic_type(&model, &argument, &LuaTypeDeclId::global("Missing")).is_none(),
                "{definition}"
            );
            assert!(!model.type_evaluation_errors().is_empty(), "{definition}");
            let parent_id = LuaTypeDeclId::global("Parent");
            assert_eq!(
                super_generic_type(
                    &model,
                    &LuaType::Ref(LuaTypeDeclId::global("Child")),
                    &parent_id,
                ),
                Some(LuaType::Generic(Rc::new(LuaGenericType::new(
                    parent_id,
                    vec![LuaType::String],
                )))),
                "query after {definition}"
            );
        }
    }

    #[test]
    #[ntest::timeout(10000)]
    fn generic_superclass_lookup_preserves_sibling_after_growing_cycle() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
---@class Parent<T>
---@class Wrap<T>
---@class A<T>: A<Wrap<T>>, Parent<integer>
---@generic T
---@param arg Parent<T>
---@return T
local function unwrap(arg) end
---@type A<string>
local arg
result = unwrap(arg)
"#,
        );
        assert_eq!(ws.expr_ty("result"), LuaType::Integer);
    }

    #[test]
    fn generic_superclass_lookup_keeps_depth_first_order_and_excludes_root() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(
            "---@class Parent<T>\n\n---@class Child: Left, Parent<string>\n\n---@class Left: Via<Parent<integer>>\n\n---@class Via<T>: T",
        );
        let model = ws.analysis.semantic_model(file);
        let parent_id = LuaTypeDeclId::global("Parent");
        let parent = LuaType::Generic(Rc::new(LuaGenericType::new(
            parent_id.clone(),
            vec![LuaType::Integer],
        )));
        assert_eq!(super_generic_type(&model, &parent, &parent_id), None);
        assert_eq!(
            super_generic_type(
                &model,
                &LuaType::Ref(LuaTypeDeclId::global("Child")),
                &parent_id,
            ),
            Some(parent)
        );
        assert!(model.type_evaluation_errors().is_empty());
    }

    #[test]
    fn generic_superclass_lookup_stops_cyclic_inheritance() {
        for definition in [
            "---@class Child: Parent\n\n---@class Parent: Child",
            "---@class Child<T>: Parent<Child<T>>\n\n---@class Parent<T>: Child<T>",
        ] {
            let mut ws = VirtualWorkspace::new();
            let file = ws.def(definition);
            let model = ws.analysis.semantic_model(file);
            assert!(
                super_generic_type(
                    &model,
                    &LuaType::Ref(LuaTypeDeclId::global("Child")),
                    &LuaTypeDeclId::global("table")
                )
                .is_none()
            );
        }
    }

    #[test]
    fn generic_superclass_lookup_preserves_valid_base_after_cycle() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def("---@class Child: Loop, Parent<integer>\n\n---@class Loop: Child\n\n---@class Parent<T>");
        let model = ws.analysis.semantic_model(file);
        let result = super_generic_type(
            &model,
            &LuaType::Ref(LuaTypeDeclId::global("Child")),
            &LuaTypeDeclId::global("Parent"),
        )
        .unwrap();
        let LuaType::Generic(generic) = result else {
            panic!("expected generic parent")
        };
        assert_eq!(generic.get_params().as_slice(), &[LuaType::Integer]);
    }

    #[test]
    fn generic_superclass_lookup_preserves_shrinking_forwarding() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def("---@class Parent<T>\n\n---@class Wrap<T>: T");
        let model = ws.analysis.semantic_model(file);
        let parent_id = LuaTypeDeclId::global("Parent");
        let parent = LuaType::Generic(Rc::new(LuaGenericType::new(
            parent_id.clone(),
            vec![LuaType::Integer],
        )));
        let mut wrapped = parent.clone();
        for _ in 0..128 {
            wrapped = LuaType::Generic(Rc::new(LuaGenericType::new(
                LuaTypeDeclId::global("Wrap"),
                vec![wrapped],
            )));
            assert_eq!(
                super_generic_type(&model, &wrapped, &parent_id),
                Some(parent.clone())
            );
        }
    }

    #[test]
    fn generic_superclass_lookup_preserves_forwarded_call_return() {
        for depth in 0..4 {
            let mut ws = VirtualWorkspace::new();
            let mut argument = "Base<integer>".to_string();
            for _ in 0..depth {
                argument = format!("Wrap<{argument}>");
            }
            ws.def(&format!(
                r#"
                ---@class Base<T>

                ---@class Wrap<T>: T

                ---@generic T
                ---@param arg Base<T>
                ---@return T
                local function unwrap(arg) end

                ---@type {argument}
                local wrapped

                result = unwrap(wrapped)
                "#,
            ));
            assert_eq!(ws.expr_ty("result"), LuaType::Integer, "depth {depth}");
        }
    }

    #[test]
    fn generic_superclass_lookup_revisits_sibling_instantiations() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(
            "---@class Child: Left, Right\n\n---@class Left: Via<Unrelated>\n\n---@class Right: Via<Parent<integer>>\n\n---@class Via<T>: T\n\n---@class Unrelated\n\n---@class Parent<T>",
        );
        let model = ws.analysis.semantic_model(file);
        let parent_id = LuaTypeDeclId::global("Parent");
        assert_eq!(
            super_generic_type(
                &model,
                &LuaType::Ref(LuaTypeDeclId::global("Child")),
                &parent_id
            ),
            Some(LuaType::Generic(Rc::new(LuaGenericType::new(
                parent_id,
                vec![LuaType::Integer],
            ))))
        );
    }

    #[test]
    fn generic_superclass_lookup_stops_self_inheritance() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def("---@class Child: Child");
        let model = ws.analysis.semantic_model(file);
        assert!(
            super_generic_type(
                &model,
                &LuaType::Ref(LuaTypeDeclId::global("Child")),
                &LuaTypeDeclId::global("Unrelated"),
            )
            .is_none()
        );
    }

    #[test]
    fn generic_superclass_lookup_finds_target_before_deeper_cycle() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def(
            "---@class Child: Middle\n\n---@class Middle: Parent<integer>, Loop\n\n---@class Loop: Cycle\n\n---@class Cycle: Loop\n\n---@class Parent<T>",
        );
        let model = ws.analysis.semantic_model(file);
        let parent_id = LuaTypeDeclId::global("Parent");
        assert_eq!(
            super_generic_type(
                &model,
                &LuaType::Ref(LuaTypeDeclId::global("Child")),
                &parent_id
            ),
            Some(LuaType::Generic(Rc::new(LuaGenericType::new(
                parent_id,
                vec![LuaType::Integer],
            ))))
        );
    }
}
