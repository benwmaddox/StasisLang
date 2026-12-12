use super::*;

fn constant(expr: &SimpleExpr, context: &EncodeContext<'_>) -> Option<i32> {
    match expr {
        SimpleExpr::Int(_)
        | SimpleExpr::ResolvedConstant {
            type_id: TYPE_ID_I32,
            ..
        } => i32::try_from(crate::ir::hir::eval_const_i64(expr)?).ok(),
        SimpleExpr::Identifier(name)
            if !context.locals.contains_key(name) && !name.contains('.') =>
        {
            match context.constants.get(name)? {
                ConstantValue::I32 {
                    value,
                    type_id: TYPE_ID_I32,
                } => Some(*value),
                _ => None,
            }
        }
        _ => None,
    }
}

// Only an independent global array and a fixed field of a struct view.
// These occupy separate allocations in the web layout. Never substitute
// memmove for a forward loop between potentially overlapping views.
pub(super) fn emit(
    statement: &SimpleStmt,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<bool, String> {
    let SimpleStmt::For {
        init,
        condition:
            SimpleCondition::Comparison {
                lhs: SimpleExpr::Identifier(counter),
                op: ComparisonOp::Lt,
                rhs: limit,
            },
        step,
        body_statements,
    } = statement
    else {
        return Ok(false);
    };
    let SimpleStmt::Let {
        name,
        expression: SimpleExpr::Int(0),
        ..
    } = init.as_ref()
    else {
        return Ok(false);
    };
    let SimpleStmt::Assign {
        target: AssignTarget::Local(next),
        op: AssignOp::Add,
        expression: SimpleExpr::Int(1),
    } = step.as_ref()
    else {
        return Ok(false);
    };
    let [SimpleStmt::Assign {
        target:
            AssignTarget::IndexedPath {
                collection_path: dst,
                index: SimpleExpr::Identifier(to),
                suffix,
                nested_index: None,
            },
        op: AssignOp::Set,
        expression:
            SimpleExpr::IndexedPath {
                collection_path: src,
                index,
                suffix: field,
                nested_index: None,
            },
    }] = body_statements.as_slice()
    else {
        return Ok(false);
    };
    let (start, from) = match index.as_ref() {
        SimpleExpr::Identifier(i) => (Some(0), i),
        SimpleExpr::Binary {
            lhs,
            op: ExprBinaryOp::Add,
            rhs,
        } => {
            let SimpleExpr::Identifier(i) = rhs.as_ref() else {
                return Ok(false);
            };
            (constant(lhs, context), i)
        }
        _ => return Ok(false),
    };
    if [next, counter, from, to].iter().any(|&i| i != name)
        || !context
            .locals
            .get(name)
            .is_some_and(|l| l.type_id == TYPE_ID_I32)
        || !suffix.is_empty()
        || !field.is_empty()
        || src.contains('.')
        || context.locals.contains_key(src)
    {
        return Ok(false);
    }
    let (Some(start), Some(n), Some(source), Some(dest)) = (
        start,
        constant(limit, context),
        context.memory.get(src),
        receiver_array_binding(context, dst, "")?,
    ) else {
        return Ok(false);
    };
    if start < 0
        || n < 16
        || n % 2 != 0
        || n > dest.len
        || n > source.len
        || start > source.len - n
        || source.scalar
        || source.type_id != TYPE_ID_I32
        || source.width != 4
        || source.stride != 4
        || dest.element_type != TYPE_ID_I32
    {
        return Ok(false);
    }
    let Some(end) = ((start + n) as u32)
        .checked_mul(4)
        .and_then(|size| source.offset.checked_add(size))
    else {
        return Ok(false);
    };
    let size = n as u32 * 4;
    let base = end - size;
    let place = context
        .struct_blocks
        .place(dest.receiver.type_id, &dest.field_name)?;
    let (Some(len), Some(view)) = (place.array_len, dest.receiver.struct_view) else {
        return Ok(false);
    };
    require_declared_receiver_len(&dest, len)?;
    emit_view_field_address(dest.receiver.index, view.len, &[view.index], place, out);
    if context.byte_ops.keys().any(|op| op.uses_bulk_memory()) {
        out.push(0x41);
        sleb(base as i32, out);
        out.push(0x41);
        sleb(size as i32, out);
        out.extend([0xfc, 0x0a, 0, 0]);
    } else {
        // Keep the baseline target free of the bulk-memory extension.
        let dst = context.scratch_i32;
        let pos = context.scratch_index;
        out.push(0x21);
        uleb(dst, out);
        out.extend([0x41, 0, 0x21]);
        uleb(pos, out);
        // Two lanes amortize the loop branch for large copies. Avoid a
        // cleanup loop or extra code for short or uneven ranges.
        let chunk = if size >= 256 && size % 16 == 0 { 16 } else { 8 };
        out.extend([0x03, 0x40]);
        for lane in (0..chunk).step_by(8) {
            out.push(0x20);
            uleb(dst, out);
            out.push(0x20);
            uleb(pos, out);
            out.extend([0x6a, 0x20]);
            uleb(pos, out);
            out.extend([0x29, 2]); // i64.load
            uleb(base + lane, out);
            out.extend([0x37, 2]); // i64.store
            uleb(lane, out);
        }
        out.push(0x20);
        uleb(pos, out);
        out.extend([0x41, chunk as u8, 0x6a, 0x22]);
        uleb(pos, out);
        out.push(0x41);
        sleb(size as i32, out);
        out.extend([0x49, 0x0d, 0, 0x0b]);
    }
    Ok(true)
}
