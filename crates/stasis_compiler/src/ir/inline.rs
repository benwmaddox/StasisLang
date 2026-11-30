//! Function bodies the native emitter may expand at a call site.

use std::collections::HashMap;

use crate::data_flow::ParameterStorageKind;
use crate::frontend::types::TypeId;
use crate::identity::FnId;
use crate::ir::hir::{AssignTarget, SimpleCondition, SimpleExpr, SimpleStmt};

/// One function body the emitter may expand at a call site instead of calling.
/// The real function is still emitted; this is only a copy of its lowered HIR.
#[derive(Debug, Clone)]
pub(crate) struct InlineBody {
    pub(crate) name: String,
    pub(crate) param_names: Vec<String>,
    pub(crate) params: Vec<TypeId>,
    pub(crate) return_type: TypeId,
    pub(crate) statements: Vec<SimpleStmt>,
    pub(crate) parameter_storage_kinds: Vec<ParameterStorageKind>,
    /// `@inline`: always expanded. Otherwise the size limits below apply.
    pub(crate) requested: bool,
    pub(crate) weight: usize,
}

pub(crate) type InlineBodies = HashMap<FnId, InlineBody>;

/// Largest unannotated body (in HIR nodes) expanded at a call site.
pub(crate) const INLINE_AUTO_BODY_WEIGHT: usize = 16;
/// HIR nodes of unannotated bodies one function may absorb.
pub(crate) const INLINE_AUTO_FUNCTION_BUDGET: usize = 256;
/// Nesting limit for unannotated bodies.
pub(crate) const INLINE_AUTO_DEPTH: usize = 2;

/// HIR nodes in a body: every statement and every expression.
pub(crate) fn hir_weight(statements: &[SimpleStmt]) -> usize {
    let mut weight = 0usize;
    walk_hir(statements, &mut |_| weight += 1);
    weight
}

pub(crate) enum HirNode<'a> {
    Statement,
    Expression(&'a SimpleExpr),
}

/// Visits every statement and expression of `statements`, parents first.
pub(crate) fn walk_hir<'a>(statements: &'a [SimpleStmt], visit: &mut dyn FnMut(HirNode<'a>)) {
    fn expression<'a>(value: &'a SimpleExpr, visit: &mut dyn FnMut(HirNode<'a>)) {
        visit(HirNode::Expression(value));
        match value {
            SimpleExpr::Condition(value) => condition(value, visit),
            SimpleExpr::IndexedPath {
                index,
                nested_index,
                ..
            } => {
                expression(index, visit);
                if let Some(nested_index) = nested_index {
                    expression(nested_index, visit);
                }
            }
            SimpleExpr::Call { args, .. } => {
                for argument in args {
                    expression(argument, visit);
                }
            }
            SimpleExpr::Unary { operand, .. } => expression(operand, visit),
            SimpleExpr::Binary { lhs, rhs, .. } => {
                expression(lhs, visit);
                expression(rhs, visit);
            }
            SimpleExpr::DefaultValue(_)
            | SimpleExpr::Int(_)
            | SimpleExpr::Float(_)
            | SimpleExpr::Bool(_)
            | SimpleExpr::StringLiteral(_)
            | SimpleExpr::ResolvedConstant { .. }
            | SimpleExpr::Identifier(_) => {}
        }
    }

    fn condition<'a>(value: &'a SimpleCondition, visit: &mut dyn FnMut(HirNode<'a>)) {
        match value {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                expression(lhs, visit);
                expression(rhs, visit);
            }
            SimpleCondition::Expr(value) => expression(value, visit),
            SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
                condition(lhs, visit);
                condition(rhs, visit);
            }
            SimpleCondition::Not(inner) => condition(inner, visit),
        }
    }

    fn target<'a>(value: &'a AssignTarget, visit: &mut dyn FnMut(HirNode<'a>)) {
        if let AssignTarget::IndexedPath {
            index,
            nested_index,
            ..
        } = value
        {
            expression(index, visit);
            if let Some(nested_index) = nested_index {
                expression(nested_index, visit);
            }
        }
    }

    fn statement<'a>(value: &'a SimpleStmt, visit: &mut dyn FnMut(HirNode<'a>)) {
        visit(HirNode::Statement);
        match value {
            SimpleStmt::Let {
                expression: value, ..
            }
            | SimpleStmt::Expr(value)
            | SimpleStmt::Return(value) => expression(value, visit),
            SimpleStmt::Assign {
                target: assign_target,
                expression: value,
                ..
            } => {
                target(assign_target, visit);
                expression(value, visit);
            }
            SimpleStmt::Convert {
                target: assign_target,
                source,
                ..
            } => {
                target(assign_target, visit);
                expression(source, visit);
            }
            SimpleStmt::If {
                condition: if_condition,
                then_statements,
                else_statements,
            } => {
                condition(if_condition, visit);
                walk_hir(then_statements, visit);
                if let Some(else_statements) = else_statements {
                    walk_hir(else_statements, visit);
                }
            }
            SimpleStmt::For {
                init,
                condition: for_condition,
                step,
                body_statements,
            } => {
                statement(init, visit);
                condition(for_condition, visit);
                statement(step, visit);
                walk_hir(body_statements, visit);
            }
            SimpleStmt::Foreach {
                body_statements, ..
            } => walk_hir(body_statements, visit),
            SimpleStmt::Noop | SimpleStmt::Continue | SimpleStmt::ReturnVoid => {}
        }
    }

    for statement_value in statements {
        statement(statement_value, visit);
    }
}
