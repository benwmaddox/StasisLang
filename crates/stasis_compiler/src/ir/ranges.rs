//! Integer range facts for one function body.
//!
//! A forward pass tracks the smallest and largest value each integer local can
//! hold: from constants, clamping `if`s, and counted `for` headers. Emitters use
//! the result to omit bounds checks an index can never fail, and the cost report
//! uses it for loop iteration bounds. Anything the pass cannot follow has no
//! range, so the caller keeps its runtime check or reports an unknown bound.
//!
//! Facts are keyed by the address of the HIR node they describe, so they are only
//! valid while the analyzed statements stay borrowed and unmoved. A lookup with
//! any other node finds nothing.

use std::collections::{BTreeMap, HashMap};

use crate::frontend::types::{
    TypeId, TypeTable, TYPE_ID_I32, TYPE_ID_U16, TYPE_ID_U32, TYPE_ID_U8,
};
use crate::ir::hir::{
    eval_const_i64, AssignOp, AssignTarget, ComparisonOp, ExprBinaryOp, ResolvedConstantValue,
    SimpleCondition, SimpleExpr, SimpleStmt,
};

/// Inclusive integer range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Interval {
    pub(crate) lo: i64,
    pub(crate) hi: i64,
}

impl Interval {
    const fn point(value: i64) -> Self {
        Self {
            lo: value,
            hi: value,
        }
    }

    fn new(lo: i64, hi: i64) -> Option<Self> {
        (lo <= hi).then_some(Self { lo, hi })
    }

    fn within(self, outer: Self) -> bool {
        self.lo >= outer.lo && self.hi <= outer.hi
    }

    fn join(self, other: Self) -> Self {
        Self {
            lo: self.lo.min(other.lo),
            hi: self.hi.max(other.hi),
        }
    }
}

fn type_range(type_id: TypeId) -> Option<Interval> {
    match type_id {
        TYPE_ID_I32 => Some(Interval {
            lo: i64::from(i32::MIN),
            hi: i64::from(i32::MAX),
        }),
        TYPE_ID_U8 => Some(Interval { lo: 0, hi: 255 }),
        TYPE_ID_U16 => Some(Interval { lo: 0, hi: 65_535 }),
        TYPE_ID_U32 => Some(Interval {
            lo: 0,
            hi: i64::from(u32::MAX),
        }),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Local {
    type_id: Option<TypeId>,
    range: Option<Interval>,
}

type Env = BTreeMap<String, Local>;

/// Proven facts for one function body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RangeFacts {
    /// Ranges of array indexes and of division and remainder dividends.
    index_ranges: HashMap<usize, Interval>,
    loop_iterations: HashMap<usize, u64>,
}

fn node_key<T>(node: &T) -> usize {
    std::ptr::from_ref(node) as usize
}

impl RangeFacts {
    /// `named_value` resolves compile-time names that are not locals: integer
    /// constants and `<collection>.max_length` of statically named collections.
    /// It must never resolve a value that can change while the function runs.
    /// `field_capacity` gives the fixed capacity of an array field of a struct
    /// type, the same length every backend checks a `local.field[i]` access
    /// against.
    pub(crate) fn analyze<'p>(
        statements: &[SimpleStmt],
        parameters: impl IntoIterator<Item = (&'p str, TypeId)>,
        named_value: &dyn Fn(&str) -> Option<i64>,
        field_capacity: &dyn Fn(TypeId, &str) -> Option<i64>,
    ) -> Self {
        let mut pass = Pass {
            facts: Self::default(),
            named_value,
            field_capacity,
        };
        let mut env = Env::new();
        for (name, type_id) in parameters {
            env.insert(
                name.to_string(),
                Local {
                    type_id: Some(type_id),
                    range: None,
                },
            );
        }
        pass.block(statements, env);
        pass.facts
    }

    /// Adds the facts of another body. Facts are keyed by node identity, so
    /// bodies that are alive at the same time never share a key.
    pub(crate) fn extend(&mut self, other: Self) {
        self.index_ranges.extend(other.index_ranges);
        self.loop_iterations.extend(other.loop_iterations);
    }

    /// Whether `index` (a node of the analyzed body) always lies in `0..len`.
    pub(crate) fn index_within(&self, index: &SimpleExpr, len: usize) -> bool {
        let Ok(len) = i64::try_from(len) else {
            return false;
        };
        self.index_ranges
            .get(&node_key(index))
            .is_some_and(|range| range.lo >= 0 && range.hi < len)
    }

    /// Whether `operand` (the left side of a division or remainder in the
    /// analyzed body) is never negative.
    pub(crate) fn non_negative(&self, operand: &SimpleExpr) -> bool {
        self.index_ranges
            .get(&node_key(operand))
            .is_some_and(|range| range.lo >= 0)
    }

    /// Upper bound on how many times the body of `for_statement` runs.
    pub(crate) fn max_iterations(&self, for_statement: &SimpleStmt) -> Option<u64> {
        self.loop_iterations.get(&node_key(for_statement)).copied()
    }
}

struct Pass<'n> {
    facts: RangeFacts,
    named_value: &'n dyn Fn(&str) -> Option<i64>,
    field_capacity: &'n dyn Fn(TypeId, &str) -> Option<i64>,
}

/// A counted loop's index and the range it holds inside the body.
struct CountedLoop {
    index: String,
    body_range: Interval,
    max_iterations: u64,
}

impl Pass<'_> {
    /// Returns the environment at the end of the block, or `None` when the block
    /// never falls through (it returns or continues on every path).
    fn block(&mut self, statements: &[SimpleStmt], mut env: Env) -> Option<Env> {
        for statement in statements {
            env = self.statement(statement, env)?;
        }
        Some(env)
    }

    fn statement(&mut self, statement: &SimpleStmt, env: Env) -> Option<Env> {
        let mut env = self.statement_effect(statement, env)?;
        // A statement that completes has passed every bounds check it always runs.
        let written = written_locals(std::slice::from_ref(statement));
        let mut checked = Vec::new();
        match statement {
            SimpleStmt::Let { expression, .. }
            | SimpleStmt::Expr(expression)
            | SimpleStmt::Return(expression) => always_indexed(expression, &mut checked),
            SimpleStmt::Assign {
                target, expression, ..
            } => {
                always_indexed_target(target, &mut checked);
                always_indexed(expression, &mut checked);
            }
            SimpleStmt::Convert { target, source, .. } => {
                always_indexed_target(target, &mut checked);
                always_indexed(source, &mut checked);
            }
            _ => {}
        }
        checked.retain(|(name, _)| !written.iter().any(|written| written == name));
        self.narrow_checked(&checked, &mut env);
        Some(env)
    }

    /// Narrows each `(local, collection)` index to the collection's capacity.
    fn narrow_checked(&self, checked: &[(&str, &str)], env: &mut Env) {
        for (name, collection) in checked {
            let Some(capacity) = self.capacity(collection, env) else {
                continue;
            };
            let Some(local) = env.get_mut(*name) else {
                continue;
            };
            let Some(current) = local.range.or_else(|| local.type_id.and_then(type_range)) else {
                continue;
            };
            if let Some(narrowed) = Interval::new(current.lo.max(0), current.hi.min(capacity - 1)) {
                local.range = Some(narrowed);
            }
        }
    }

    /// The capacity a completed access to `collection` was checked against: a
    /// named collection's `max_length`, or the field capacity of a struct local
    /// such as a parameter (`run.mines`).
    fn capacity(&self, collection: &str, env: &Env) -> Option<i64> {
        match collection.split_once('.') {
            Some((root, field)) if env.contains_key(root) => {
                (self.field_capacity)(env.get(root)?.type_id?, field)
            }
            None if env.contains_key(collection) => None,
            _ => (self.named_value)(&format!("{collection}.max_length")),
        }
    }

    fn statement_effect(&mut self, statement: &SimpleStmt, mut env: Env) -> Option<Env> {
        match statement {
            SimpleStmt::Noop => {}
            SimpleStmt::Let {
                name,
                type_id,
                expression,
            } => {
                self.record_expr(expression, &env);
                let type_id = type_id.or_else(|| self.inferred_type(expression, &env));
                let range = self
                    .eval(expression, &env)
                    .filter(|range| fits(*range, type_id));
                env.insert(name.clone(), Local { type_id, range });
            }
            SimpleStmt::Assign {
                target,
                op,
                expression,
            } => {
                self.record_target(target, &env);
                self.record_expr(expression, &env);
                if let AssignTarget::Local(name) = target {
                    let previous = env.get(name).copied().unwrap_or(Local {
                        type_id: None,
                        range: None,
                    });
                    let value = self.eval(expression, &env);
                    let range = match op {
                        AssignOp::Set => value,
                        _ => previous
                            .range
                            .zip(value)
                            .and_then(|(old, value)| apply_assign_op(*op, old, value)),
                    }
                    .filter(|range| fits(*range, previous.type_id));
                    env.insert(
                        name.clone(),
                        Local {
                            type_id: previous.type_id,
                            range,
                        },
                    );
                }
            }
            SimpleStmt::Convert { target, source, .. } => {
                self.record_target(target, &env);
                self.record_expr(source, &env);
                if let AssignTarget::Local(name) = target {
                    forget(&mut env, name);
                }
            }
            SimpleStmt::If {
                condition,
                then_statements,
                else_statements,
            } => {
                self.record_condition(condition, &env);
                let mut checked = Vec::new();
                always_indexed_condition(condition, &mut checked);
                self.narrow_checked(&checked, &mut env);
                let then_env = self.branch_env(condition, true, &env);
                let else_env = self.branch_env(condition, false, &env);
                let then_end = self.block(then_statements, then_env);
                let else_end = match else_statements {
                    Some(statements) => self.block(statements, else_env),
                    None => Some(else_env),
                };
                return match (then_end, else_end) {
                    (Some(then_end), Some(else_end)) => Some(join_envs(&then_end, &else_end)),
                    (Some(end), None) | (None, Some(end)) => Some(end),
                    (None, None) => None,
                };
            }
            SimpleStmt::For {
                init,
                condition,
                step,
                body_statements,
            } => {
                let entry = self.statement(init, env)?;
                let mut header = entry.clone();
                for name in written_locals(body_statements)
                    .into_iter()
                    .chain(written_locals(std::slice::from_ref(step.as_ref())))
                {
                    forget(&mut header, &name);
                }
                self.record_condition(condition, &header);
                self.record_statement_exprs(step, &header);
                let mut body_env = header.clone();
                if let Some(counted) =
                    self.counted_loop(init, condition, step, body_statements, &entry, &header)
                {
                    self.facts
                        .loop_iterations
                        .insert(node_key(statement), counted.max_iterations);
                    if let Some(local) = body_env.get_mut(&counted.index) {
                        local.range = Some(counted.body_range);
                    }
                }
                self.block(body_statements, body_env);
                return Some(header);
            }
            SimpleStmt::Foreach {
                item_name,
                index_name,
                body_statements,
                ..
            } => {
                for name in written_locals(body_statements) {
                    forget(&mut env, &name);
                }
                let mut body_env = env.clone();
                for name in std::iter::once(item_name).chain(index_name) {
                    body_env.insert(
                        name.clone(),
                        Local {
                            type_id: None,
                            range: None,
                        },
                    );
                }
                self.block(body_statements, body_env);
            }
            SimpleStmt::Expr(expression) => self.record_expr(expression, &env),
            SimpleStmt::Return(expression) => {
                self.record_expr(expression, &env);
                return None;
            }
            SimpleStmt::Continue | SimpleStmt::ReturnVoid => return None,
        }
        Some(env)
    }

    /// Matches `index = start; index < bound; index += step` (and the downward
    /// `index >= bound; index -= step` form) where the body never writes the
    /// index, the bound cannot change inside the loop, and the step cannot wrap.
    fn counted_loop(
        &self,
        init: &SimpleStmt,
        condition: &SimpleCondition,
        step: &SimpleStmt,
        body_statements: &[SimpleStmt],
        entry: &Env,
        header: &Env,
    ) -> Option<CountedLoop> {
        let index = match init {
            SimpleStmt::Let { name, .. }
            | SimpleStmt::Assign {
                target: AssignTarget::Local(name),
                op: AssignOp::Set,
                ..
            } => name,
            _ => return None,
        };
        if written_locals(body_statements).contains(index) {
            return None;
        }
        let local = entry.get(index)?;
        let start = local.range?;
        let index_type = type_range(local.type_id?)?;
        let delta = step_delta(step, index, header, self)?;
        let (op, bound) = loop_comparison(condition, index)?;
        let bound = self.eval(bound, header)?;
        let (body_range, max_iterations) = if delta > 0 {
            let hi = match op {
                ComparisonOp::Lt => bound.hi.checked_sub(1)?,
                ComparisonOp::Le => bound.hi,
                _ => return None,
            };
            // The step after the last iteration must not wrap past the type.
            if hi.checked_add(delta)? > index_type.hi {
                return None;
            }
            let span = hi.checked_sub(start.lo)?;
            let iterations = if span < 0 { 0 } else { span / delta + 1 };
            (Interval::new(start.lo, hi), iterations)
        } else {
            let lo = match op {
                ComparisonOp::Gt => bound.lo.checked_add(1)?,
                ComparisonOp::Ge => bound.lo,
                _ => return None,
            };
            if lo.checked_add(delta)? < index_type.lo {
                return None;
            }
            let span = start.hi.checked_sub(lo)?;
            let iterations = if span < 0 { 0 } else { span / -delta + 1 };
            (Interval::new(lo, start.hi), iterations)
        };
        Some(CountedLoop {
            index: index.clone(),
            // An empty range means the body never runs.
            body_range: body_range.unwrap_or(Interval::point(start.lo)),
            max_iterations: u64::try_from(max_iterations).ok()?,
        })
    }

    fn inferred_type(&self, expression: &SimpleExpr, env: &Env) -> Option<TypeId> {
        match expression {
            SimpleExpr::Int(_) => Some(TYPE_ID_I32),
            SimpleExpr::ResolvedConstant {
                type_id,
                value: ResolvedConstantValue::Scalar { nominal_origin, .. },
                ..
            } if nominal_origin.is_none() => Some(*type_id),
            SimpleExpr::Identifier(name) => env.get(name).and_then(|local| local.type_id),
            _ if self.i32_arithmetic(expression, env) => Some(TYPE_ID_I32),
            _ => None,
        }
    }

    /// Whether every operand of `expression` is an `i32` local or an untyped
    /// literal, so its arithmetic happens in `i32`.
    fn i32_arithmetic(&self, expression: &SimpleExpr, env: &Env) -> bool {
        match expression {
            SimpleExpr::Int(_) => true,
            SimpleExpr::Identifier(name) => match env.get(name) {
                Some(local) => local.type_id == Some(TYPE_ID_I32),
                None => false,
            },
            SimpleExpr::Binary { lhs, op, rhs } => {
                matches!(
                    op,
                    ExprBinaryOp::Add
                        | ExprBinaryOp::Subtract
                        | ExprBinaryOp::Multiply
                        | ExprBinaryOp::Divide
                        | ExprBinaryOp::Remainder
                ) && self.i32_arithmetic(lhs, env)
                    && self.i32_arithmetic(rhs, env)
            }
            _ => false,
        }
    }

    fn eval(&self, expression: &SimpleExpr, env: &Env) -> Option<Interval> {
        if let Some(value) = eval_const_i64(expression) {
            return Some(Interval::point(value));
        }
        match expression {
            SimpleExpr::Identifier(name) => {
                if let Some(local) = env.get(name) {
                    return local.range;
                }
                let root = name.split('.').next().unwrap_or(name);
                if env.contains_key(root) {
                    return None;
                }
                (self.named_value)(name).map(Interval::point)
            }
            SimpleExpr::Binary { lhs, op, rhs } => {
                if *op == ExprBinaryOp::BitAnd {
                    // A non-negative mask bounds the result whatever the other side holds.
                    let mask = [lhs, rhs]
                        .into_iter()
                        .filter_map(|side| self.eval(side, env))
                        .filter(|side| side.lo >= 0)
                        .map(|side| side.hi)
                        .min()?;
                    return Some(Interval { lo: 0, hi: mask });
                }
                let lhs_range = self.eval(lhs, env)?;
                let rhs_range = self.eval(rhs, env)?;
                let operands_i32 = self.i32_or_constant(lhs, env) && self.i32_or_constant(rhs, env);
                if !operands_i32 {
                    return None;
                }
                let result = binary_range(*op, lhs_range, rhs_range)?;
                fits(result, Some(TYPE_ID_I32)).then_some(result)
            }
            _ => None,
        }
    }

    fn i32_or_constant(&self, expression: &SimpleExpr, env: &Env) -> bool {
        match expression {
            SimpleExpr::ResolvedConstant { type_id, .. } => *type_id == TYPE_ID_I32,
            SimpleExpr::Identifier(name) if !env.contains_key(name) => {
                let root = name.split('.').next().unwrap_or(name);
                !env.contains_key(root) && (self.named_value)(name).is_some()
            }
            SimpleExpr::Binary { lhs, rhs, .. } => {
                self.i32_or_constant(lhs, env) && self.i32_or_constant(rhs, env)
            }
            _ => self.i32_arithmetic(expression, env),
        }
    }

    /// The environment after `condition` evaluated to `holds`: refined by the
    /// comparison and narrowed by the accesses that ran and passed their checks.
    fn branch_env(&self, condition: &SimpleCondition, holds: bool, env: &Env) -> Env {
        let mut branch = self.refined(condition, holds, env);
        let mut checked = Vec::new();
        indexed_when(condition, holds, &mut checked);
        self.narrow_checked(&checked, &mut branch);
        branch
    }

    fn refined(&self, condition: &SimpleCondition, holds: bool, env: &Env) -> Env {
        let mut refined = env.clone();
        self.refine(condition, holds, &mut refined);
        refined
    }

    /// Narrows locals using what `condition == holds` implies. A contradiction
    /// leaves the environment as it was rather than claiming the path is dead.
    fn refine(&self, condition: &SimpleCondition, holds: bool, env: &mut Env) {
        match condition {
            SimpleCondition::Not(inner) => self.refine(inner, !holds, env),
            SimpleCondition::And(left, right) if holds => {
                self.refine(left, true, env);
                self.refine(right, true, env);
            }
            SimpleCondition::Or(left, right) if !holds => {
                self.refine(left, false, env);
                self.refine(right, false, env);
            }
            SimpleCondition::Comparison { lhs, op, rhs } => {
                let op = if holds { *op } else { negate(*op) };
                if let SimpleExpr::Identifier(name) = lhs {
                    self.narrow(name, op, rhs, env);
                }
                if let SimpleExpr::Identifier(name) = rhs {
                    self.narrow(name, mirror(op), lhs, env);
                }
            }
            _ => {}
        }
    }

    fn narrow(&self, name: &str, op: ComparisonOp, other: &SimpleExpr, env: &mut Env) {
        let Some(other) = self.eval(other, env) else {
            return;
        };
        let Some(local) = env.get_mut(name) else {
            return;
        };
        let Some(current) = local.range.or_else(|| local.type_id.and_then(type_range)) else {
            return;
        };
        let narrowed = match op {
            ComparisonOp::Lt => other
                .hi
                .checked_sub(1)
                .and_then(|hi| Interval::new(current.lo, current.hi.min(hi))),
            ComparisonOp::Le => Interval::new(current.lo, current.hi.min(other.hi)),
            ComparisonOp::Gt => other
                .lo
                .checked_add(1)
                .and_then(|lo| Interval::new(current.lo.max(lo), current.hi)),
            ComparisonOp::Ge => Interval::new(current.lo.max(other.lo), current.hi),
            ComparisonOp::Eq => Interval::new(current.lo.max(other.lo), current.hi.min(other.hi)),
            ComparisonOp::Ne => Some(current),
        };
        if let Some(narrowed) = narrowed {
            local.range = Some(narrowed);
        }
    }

    fn record_index(&mut self, index: &SimpleExpr, env: &Env) {
        if let Some(range) = self.eval(index, env) {
            self.facts.index_ranges.insert(node_key(index), range);
        }
    }

    fn record_target(&mut self, target: &AssignTarget, env: &Env) {
        if let AssignTarget::IndexedPath {
            index,
            nested_index,
            ..
        } = target
        {
            self.record_index(index, env);
            self.record_expr(index, env);
            if let Some(nested) = nested_index {
                self.record_index(nested, env);
                self.record_expr(nested, env);
            }
        }
    }

    fn record_statement_exprs(&mut self, statement: &SimpleStmt, env: &Env) {
        match statement {
            SimpleStmt::Let { expression, .. } | SimpleStmt::Expr(expression) => {
                self.record_expr(expression, env);
            }
            SimpleStmt::Assign {
                target, expression, ..
            } => {
                self.record_target(target, env);
                self.record_expr(expression, env);
            }
            SimpleStmt::Convert { target, source, .. } => {
                self.record_target(target, env);
                self.record_expr(source, env);
            }
            _ => {}
        }
    }

    fn record_expr(&mut self, expression: &SimpleExpr, env: &Env) {
        match expression {
            SimpleExpr::IndexedPath {
                index,
                nested_index,
                ..
            } => {
                self.record_index(index, env);
                self.record_expr(index, env);
                if let Some(nested) = nested_index {
                    self.record_index(nested, env);
                    self.record_expr(nested, env);
                }
            }
            SimpleExpr::Call { args, .. } => {
                for arg in args {
                    self.record_expr(arg, env);
                }
            }
            SimpleExpr::Unary { operand, .. } => self.record_expr(operand, env),
            SimpleExpr::Binary { lhs, op, rhs } => {
                // A dividend known to be non-negative divides by a power of
                // two with a plain shift or mask.
                if matches!(op, ExprBinaryOp::Divide | ExprBinaryOp::Remainder) {
                    self.record_index(lhs, env);
                }
                self.record_expr(lhs, env);
                self.record_expr(rhs, env);
            }
            SimpleExpr::Condition(condition) => self.record_condition(condition, env),
            _ => {}
        }
    }

    fn record_condition(&mut self, condition: &SimpleCondition, env: &Env) {
        match condition {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                self.record_expr(lhs, env);
                self.record_expr(rhs, env);
            }
            SimpleCondition::Expr(expression) => self.record_expr(expression, env),
            // `&&` and `||` short-circuit: the right side only runs when the
            // left side was true (`&&`) or false (`||`).
            SimpleCondition::And(left, right) | SimpleCondition::Or(left, right) => {
                self.record_condition(left, env);
                let holds = matches!(condition, SimpleCondition::And(..));
                self.record_condition(right, &self.branch_env(left, holds, env));
            }
            SimpleCondition::Not(inner) => self.record_condition(inner, env),
        }
    }
}

fn fits(range: Interval, type_id: Option<TypeId>) -> bool {
    type_id
        .and_then(type_range)
        .is_some_and(|bounds| range.within(bounds))
}

fn forget(env: &mut Env, name: &str) {
    if let Some(local) = env.get_mut(name) {
        local.range = None;
    }
}

fn join_envs(left: &Env, right: &Env) -> Env {
    left.iter()
        .filter_map(|(name, local)| {
            let other = right.get(name)?;
            let range = local
                .range
                .zip(other.range)
                .map(|(left, right)| left.join(right));
            let type_id = (local.type_id == other.type_id)
                .then_some(local.type_id)
                .flatten();
            Some((name.clone(), Local { type_id, range }))
        })
        .collect()
}

fn apply_assign_op(op: AssignOp, old: Interval, value: Interval) -> Option<Interval> {
    let binary = match op {
        AssignOp::Set => return Some(value),
        AssignOp::Add => ExprBinaryOp::Add,
        AssignOp::Sub => ExprBinaryOp::Subtract,
        AssignOp::Mul => ExprBinaryOp::Multiply,
        AssignOp::Div => ExprBinaryOp::Divide,
        AssignOp::Mod => ExprBinaryOp::Remainder,
    };
    binary_range(binary, old, value)
}

fn binary_range(op: ExprBinaryOp, lhs: Interval, rhs: Interval) -> Option<Interval> {
    match op {
        ExprBinaryOp::Add => {
            Interval::new(lhs.lo.checked_add(rhs.lo)?, lhs.hi.checked_add(rhs.hi)?)
        }
        ExprBinaryOp::Subtract => {
            Interval::new(lhs.lo.checked_sub(rhs.hi)?, lhs.hi.checked_sub(rhs.lo)?)
        }
        ExprBinaryOp::Multiply => {
            let products = [
                lhs.lo.checked_mul(rhs.lo)?,
                lhs.lo.checked_mul(rhs.hi)?,
                lhs.hi.checked_mul(rhs.lo)?,
                lhs.hi.checked_mul(rhs.hi)?,
            ];
            Interval::new(*products.iter().min()?, *products.iter().max()?)
        }
        // Only a positive constant divisor is followed.
        ExprBinaryOp::Divide if rhs.lo == rhs.hi && rhs.lo > 0 => {
            Interval::new(lhs.lo / rhs.lo, lhs.hi / rhs.lo)
        }
        // Remainder takes the dividend's sign and stays below the divisor.
        ExprBinaryOp::Remainder if rhs.lo == rhs.hi && rhs.lo > 0 => {
            let limit = rhs.lo - 1;
            let lo = if lhs.lo >= 0 { 0 } else { -limit.min(-lhs.lo) };
            let hi = if lhs.hi <= 0 { 0 } else { limit.min(lhs.hi) };
            Interval::new(lo, hi)
        }
        _ => None,
    }
}

/// The signed amount `step` adds to `index` each iteration.
fn step_delta(step: &SimpleStmt, index: &str, env: &Env, pass: &Pass<'_>) -> Option<i64> {
    let constant = |expression: &SimpleExpr| {
        pass.eval(expression, env)
            .filter(|range| range.lo == range.hi && range.lo > 0)
            .map(|range| range.lo)
    };
    let SimpleStmt::Assign {
        target: AssignTarget::Local(target),
        op,
        expression,
    } = step
    else {
        return None;
    };
    if target != index {
        return None;
    }
    match op {
        AssignOp::Add => constant(expression),
        AssignOp::Sub => constant(expression)?.checked_neg(),
        AssignOp::Set => {
            let SimpleExpr::Binary { lhs, op, rhs } = expression else {
                return None;
            };
            if !matches!(lhs.as_ref(), SimpleExpr::Identifier(name) if name == index) {
                return None;
            }
            match op {
                ExprBinaryOp::Add => constant(rhs),
                ExprBinaryOp::Subtract => constant(rhs)?.checked_neg(),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Finds `index <op> bound` in the condition, or in one side of an `&&`.
fn loop_comparison<'c>(
    condition: &'c SimpleCondition,
    index: &str,
) -> Option<(ComparisonOp, &'c SimpleExpr)> {
    match condition {
        SimpleCondition::Comparison { lhs, op, rhs } => {
            if matches!(lhs, SimpleExpr::Identifier(name) if name == index) {
                Some((*op, rhs))
            } else if matches!(rhs, SimpleExpr::Identifier(name) if name == index) {
                Some((mirror(*op), lhs))
            } else {
                None
            }
        }
        SimpleCondition::And(left, right) => {
            loop_comparison(left, index).or_else(|| loop_comparison(right, index))
        }
        _ => None,
    }
}

const fn negate(op: ComparisonOp) -> ComparisonOp {
    match op {
        ComparisonOp::Eq => ComparisonOp::Ne,
        ComparisonOp::Ne => ComparisonOp::Eq,
        ComparisonOp::Lt => ComparisonOp::Ge,
        ComparisonOp::Le => ComparisonOp::Gt,
        ComparisonOp::Gt => ComparisonOp::Le,
        ComparisonOp::Ge => ComparisonOp::Lt,
    }
}

/// `a op b` as `b mirror(op) a`.
const fn mirror(op: ComparisonOp) -> ComparisonOp {
    match op {
        ComparisonOp::Lt => ComparisonOp::Gt,
        ComparisonOp::Le => ComparisonOp::Ge,
        ComparisonOp::Gt => ComparisonOp::Lt,
        ComparisonOp::Ge => ComparisonOp::Le,
        other => other,
    }
}

/// `(index local, collection)` pairs for indexed accesses that always run when
/// `expression` is evaluated. Conditions are skipped: `&&` and `||` may not
/// evaluate their right side.
fn always_indexed<'e>(expression: &'e SimpleExpr, out: &mut Vec<(&'e str, &'e str)>) {
    match expression {
        SimpleExpr::IndexedPath {
            collection_path,
            index,
            nested_index,
            ..
        } => {
            // A nested path checks against flattened storage; leave it alone.
            if let (SimpleExpr::Identifier(name), None) = (index.as_ref(), nested_index) {
                out.push((name, collection_path));
            }
            always_indexed(index, out);
            if let Some(nested) = nested_index {
                always_indexed(nested, out);
            }
        }
        SimpleExpr::Call { args, .. } => {
            for arg in args {
                always_indexed(arg, out);
            }
        }
        SimpleExpr::Unary { operand, .. } => always_indexed(operand, out),
        SimpleExpr::Binary { lhs, rhs, .. } => {
            always_indexed(lhs, out);
            always_indexed(rhs, out);
        }
        SimpleExpr::Condition(condition) => always_indexed_condition(condition, out),
        _ => {}
    }
}

fn always_indexed_target<'e>(target: &'e AssignTarget, out: &mut Vec<(&'e str, &'e str)>) {
    if let AssignTarget::IndexedPath {
        collection_path,
        index,
        nested_index,
        ..
    } = target
    {
        if let (SimpleExpr::Identifier(name), None) = (index, nested_index) {
            out.push((name, collection_path));
        }
        always_indexed(index, out);
        if let Some(nested) = nested_index {
            always_indexed(nested, out);
        }
    }
}

/// Accesses an `if` condition always evaluates: both sides of a comparison and
/// the left side of `&&` and `||`.
fn always_indexed_condition<'e>(condition: &'e SimpleCondition, out: &mut Vec<(&'e str, &'e str)>) {
    match condition {
        SimpleCondition::Comparison { lhs, rhs, .. } => {
            always_indexed(lhs, out);
            always_indexed(rhs, out);
        }
        SimpleCondition::Expr(expression) => always_indexed(expression, out),
        SimpleCondition::And(left, _) | SimpleCondition::Or(left, _) => {
            always_indexed_condition(left, out);
        }
        SimpleCondition::Not(inner) => always_indexed_condition(inner, out),
    }
}

/// Accesses that have run whenever `condition` evaluates to `holds`. A true
/// `&&` and a false `||` evaluated both sides; otherwise only the left side is
/// certain to have run.
fn indexed_when<'e>(
    condition: &'e SimpleCondition,
    holds: bool,
    out: &mut Vec<(&'e str, &'e str)>,
) {
    match condition {
        SimpleCondition::And(left, right) if holds => {
            indexed_when(left, true, out);
            indexed_when(right, true, out);
        }
        SimpleCondition::Or(left, right) if !holds => {
            indexed_when(left, false, out);
            indexed_when(right, false, out);
        }
        SimpleCondition::Not(inner) => indexed_when(inner, !holds, out),
        _ => always_indexed_condition(condition, out),
    }
}

/// The fixed capacity of `field` on struct type `struct_type`, for
/// `RangeFacts::analyze`. Only direct fields: a dotted path has none.
pub(crate) fn struct_field_capacity(
    types: &TypeTable,
    field_types: &BTreeMap<TypeId, BTreeMap<String, TypeId>>,
    struct_type: TypeId,
    field: &str,
) -> Option<i64> {
    let field_type = field_types.get(&struct_type)?.get(field)?;
    types.fixed_collection_len(*field_type).map(i64::from)
}

/// Every local assigned or converted anywhere in `statements`, nested blocks included.
pub(crate) fn written_locals(statements: &[SimpleStmt]) -> Vec<String> {
    let mut names = Vec::new();
    collect_written(statements, &mut names);
    names
}

fn collect_written(statements: &[SimpleStmt], names: &mut Vec<String>) {
    for statement in statements {
        match statement {
            SimpleStmt::Assign {
                target: AssignTarget::Local(name),
                ..
            }
            | SimpleStmt::Convert {
                target: AssignTarget::Local(name),
                ..
            } => names.push(name.clone()),
            SimpleStmt::If {
                then_statements,
                else_statements,
                ..
            } => {
                collect_written(then_statements, names);
                if let Some(statements) = else_statements {
                    collect_written(statements, names);
                }
            }
            SimpleStmt::For {
                init,
                step,
                body_statements,
                ..
            } => {
                collect_written(std::slice::from_ref(init.as_ref()), names);
                collect_written(std::slice::from_ref(step.as_ref()), names);
                collect_written(body_statements, names);
            }
            SimpleStmt::Foreach {
                body_statements, ..
            } => collect_written(body_statements, names),
            _ => {}
        }
    }
}
