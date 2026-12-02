use crate::backend::compile_analysis::{StructLiteralCatalog, StructLiteralFieldKind};
use crate::frontend::types::TypeTable;
use crate::ir::hir::{
    eval_const_i64, AssignOp, AssignTarget, ComparisonOp, ConversionKind, DebugStatement,
    ExprBinaryOp, ExprUnaryOp, ParsedSimpleStatements, SimpleCondition, SimpleExpr, SimpleStmt,
};

pub(crate) fn parse_simple_statements_with_debug(
    block_text: &str,
    type_table: &mut TypeTable,
    literals: &StructLiteralCatalog,
) -> Result<ParsedSimpleStatements, String> {
    parse_simple_statements_with_debug_at(block_text, type_table, 0, literals)
}

fn parse_simple_statements_with_debug_at(
    block_text: &str,
    type_table: &mut TypeTable,
    block_offset: usize,
    literals: &StructLiteralCatalog,
) -> Result<ParsedSimpleStatements, String> {
    let leading = block_text.len() - block_text.trim_start().len();
    let trimmed = block_text.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return Err("expected function body block enclosed in '{...}'".to_string());
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let inner_offset = block_offset
        .checked_add(leading)
        .and_then(|offset| offset.checked_add(1))
        .ok_or_else(|| "statement source offset overflow".to_string())?;
    let mut statements = Vec::new();
    let mut debug_statements = Vec::new();
    let mut cursor = 0usize;
    while cursor < inner.len() {
        cursor = skip_ascii_whitespace_and_comments(inner, cursor);
        if cursor >= inner.len() {
            break;
        }
        if starts_with_keyword(inner, cursor, "let") {
            let let_start = cursor;
            let semicolon = find_statement_terminator(inner, cursor)?;
            let statement_text = inner[let_start..semicolon].trim();
            let statement_offset = inner_offset.saturating_add(slice_offset(inner, statement_text));
            reject_struct_literal(statement_text)?;
            let statement = parse_let_statement_at(statement_text, type_table, statement_offset)?;
            statements.push(statement);
            debug_statements.push(debug_statement(inner_offset, let_start, Vec::new())?);
            cursor = semicolon + 1;
            continue;
        }
        if starts_with_keyword(inner, cursor, "return") {
            let return_start = cursor;
            let semicolon = find_statement_terminator(inner, cursor)?;
            let statement_text = inner[return_start..semicolon].trim();
            let statement_offset = inner_offset.saturating_add(slice_offset(inner, statement_text));
            reject_struct_literal(statement_text)?;
            let statement = parse_return_statement_at(statement_text, statement_offset)?;
            statements.push(statement);
            debug_statements.push(debug_statement(inner_offset, return_start, Vec::new())?);
            cursor = semicolon + 1;
            continue;
        }
        if starts_with_keyword(inner, cursor, "continue") {
            let continue_start = cursor;
            let semicolon = find_statement_terminator(inner, cursor)?;
            let statement_text = inner[continue_start..semicolon].trim();
            let statement = parse_continue_statement(statement_text)?;
            statements.push(statement);
            debug_statements.push(debug_statement(inner_offset, continue_start, Vec::new())?);
            cursor = semicolon + 1;
            continue;
        }
        if starts_with_keyword(inner, cursor, "for") {
            let (statement, debug, next_cursor) =
                parse_for_statement_at(inner, cursor, type_table, inner_offset, literals)?;
            statements.push(statement);
            debug_statements.push(debug);
            cursor = next_cursor;
            continue;
        }
        if starts_with_keyword(inner, cursor, "foreach") {
            let (statement, debug, next_cursor) =
                parse_foreach_statement_at(inner, cursor, type_table, inner_offset, literals)?;
            statements.push(statement);
            debug_statements.push(debug);
            cursor = next_cursor;
            continue;
        }
        if starts_with_keyword(inner, cursor, "if") {
            let (statement, debug, next_cursor) =
                parse_if_statement_at(inner, cursor, type_table, inner_offset, literals)?;
            statements.push(statement);
            debug_statements.push(debug);
            cursor = next_cursor;
            continue;
        }
        if starts_with_keyword(inner, cursor, "while") {
            return Err(format!(
                "unsupported statement in function body near '{}'",
                snippet_from(inner, cursor)
            ));
        }
        if looks_like_from_conversion_statement(inner, cursor) {
            let start = cursor;
            let semicolon = find_statement_terminator(inner, cursor)?;
            let statement_text = inner[start..semicolon].trim();
            let statement_offset = inner_offset.saturating_add(slice_offset(inner, statement_text));
            reject_struct_literal(statement_text)?;
            let statement = parse_from_conversion_statement_at(statement_text, statement_offset)?;
            statements.push(statement);
            debug_statements.push(debug_statement(inner_offset, start, Vec::new())?);
            cursor = semicolon + 1;
            continue;
        }
        if looks_like_assignment(inner, cursor) {
            let assignment_start = cursor;
            let semicolon = find_statement_terminator(inner, cursor)?;
            let statement_text = inner[assignment_start..semicolon].trim();
            let statement_offset = inner_offset.saturating_add(slice_offset(inner, statement_text));
            if let Some(stores) = expand_struct_literal_assignment(statement_text, literals)? {
                // A struct literal is one store per field into existing storage.
                for store in stores {
                    statements.push(parse_assignment_statement_at(&store, statement_offset)?);
                    debug_statements.push(debug_statement(
                        inner_offset,
                        assignment_start,
                        Vec::new(),
                    )?);
                }
                cursor = semicolon + 1;
                continue;
            }
            let statement = parse_assignment_statement_at(statement_text, statement_offset)?;
            statements.push(statement);
            debug_statements.push(debug_statement(inner_offset, assignment_start, Vec::new())?);
            cursor = semicolon + 1;
            continue;
        }
        if looks_like_call_statement(inner, cursor) {
            let call_start = cursor;
            let semicolon = find_statement_terminator(inner, cursor)?;
            let statement_text = inner[call_start..semicolon].trim();
            let statement_offset = inner_offset.saturating_add(slice_offset(inner, statement_text));
            reject_struct_literal(statement_text)?;
            let statement = parse_call_statement_at(statement_text, statement_offset)?;
            statements.push(statement);
            debug_statements.push(debug_statement(inner_offset, call_start, Vec::new())?);
            cursor = semicolon + 1;
            continue;
        }
        return Err(format!(
            "unsupported statement in function body near '{}'",
            snippet_from(inner, cursor)
        ));
    }
    Ok(ParsedSimpleStatements {
        statements,
        debug_statements,
    })
}

fn debug_statement(
    base: usize,
    relative: usize,
    children: Vec<DebugStatement>,
) -> Result<DebugStatement, String> {
    Ok(DebugStatement {
        source_offset: u32::try_from(base.saturating_add(relative))
            .map_err(|_| "statement source offset exceeds u32".to_string())?,
        children,
    })
}

/// The first `Name { ... }` struct literal in a statement, outside strings:
/// (name start, opening brace). Statements never contain other braces.
pub(crate) fn find_struct_literal(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut in_string = false;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if byte == b'\\' {
                index += 1;
            } else if byte == b'"' {
                in_string = false;
            }
        } else if byte == b'"' {
            in_string = true;
        } else if byte == b'{' {
            let mut end = index;
            while end > 0 && bytes[end - 1].is_ascii_whitespace() {
                end -= 1;
            }
            let mut start = end;
            while start > 0
                && (bytes[start - 1].is_ascii_alphanumeric()
                    || bytes[start - 1] == b'_'
                    || bytes[start - 1] == b'.')
            {
                start -= 1;
            }
            if start < end && &text[start..end] != "else" {
                return Some((start, index));
            }
        }
        index += 1;
    }
    None
}

fn struct_literal_placement_error(text: &str, name_start: usize, brace: usize) -> String {
    let name = text[name_start..brace].trim();
    format!(
        "struct literal '{name} {{ ... }}' must be assigned into existing global struct storage, \
         e.g. 'state.value = {name} {{ ... }};'"
    )
}

fn reject_struct_literal(statement_text: &str) -> Result<(), String> {
    match find_struct_literal(statement_text) {
        Some((name_start, brace)) => Err(struct_literal_placement_error(
            statement_text,
            name_start,
            brace,
        )),
        None => Ok(()),
    }
}

/// Splits `text` at `separator` bytes outside parentheses, brackets, braces
/// and strings.
fn split_top_level(text: &str, separator: u8) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if byte == b'\\' {
                index += 1;
            } else if byte == b'"' {
                in_string = false;
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                _ if byte == separator && depth == 0 => {
                    parts.push(&text[start..index]);
                    start = index + 1;
                }
                _ => {}
            }
        }
        index += 1;
    }
    parts.push(&text[start..]);
    parts
}

/// `Name { ... }` spanning all of `text`: (name, inner field text).
fn whole_struct_literal(text: &str) -> Option<(&str, &str)> {
    let text = text.trim();
    let (name_start, brace) = find_struct_literal(text)?;
    if name_start != 0 || !text.ends_with('}') {
        return None;
    }
    let inner = &text[brace + 1..text.len() - 1];
    // The braces must pair with each other, not close an earlier group.
    let mut depth = 0i32;
    for byte in inner.bytes() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some((text[..brace].trim(), inner))
}

/// Whether `expression` reads `path` or something inside it.
fn reads_path(expression: &str, path: &str) -> bool {
    let bytes = expression.as_bytes();
    let mut search = 0;
    while let Some(found) = expression[search..].find(path) {
        let start = search + found;
        let end = start + path.len();
        let before_ok = start == 0 || {
            let byte = bytes[start - 1];
            !(byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.')
        };
        let after_ok = end == bytes.len() || {
            let byte = bytes[end];
            !(byte.is_ascii_alphanumeric() || byte == b'_')
        };
        if before_ok && after_ok {
            return true;
        }
        search = end;
    }
    false
}

/// `target = Name { field: value, ... }` as one `target.field = value` store
/// per declared field. Omitted scalar fields store their declared default
/// (or zero) and nested structs are filled the same way.
fn expand_struct_literal_assignment(
    statement_text: &str,
    literals: &StructLiteralCatalog,
) -> Result<Option<Vec<String>>, String> {
    let Some((name_start, brace)) = find_struct_literal(statement_text) else {
        return Ok(None);
    };
    let assignment = split_top_level(statement_text, b'=');
    let plain = assignment.len() == 2
        && !assignment[0]
            .trim_end()
            .ends_with(|c: char| "+-*/%&|^<>!".contains(c));
    let literal = if plain {
        whole_struct_literal(assignment[1])
    } else {
        None
    };
    let Some((name, inner)) = literal else {
        return Err(struct_literal_placement_error(
            statement_text,
            name_start,
            brace,
        ));
    };
    let target = assignment[0].trim();
    let mut stores = Vec::new();
    expand_struct_literal_into(target, name, inner, literals, &mut stores)?;
    Ok(Some(stores))
}

fn expand_struct_literal_into(
    target: &str,
    name: &str,
    inner: &str,
    literals: &StructLiteralCatalog,
    stores: &mut Vec<String>,
) -> Result<(), String> {
    let bare = name.rsplit('.').next().unwrap_or(name);
    let fields = match literals.get(bare) {
        Some(Some(fields)) => fields,
        Some(None) => {
            return Err(format!(
                "struct literal type '{name}' is declared by more than one module"
            ))
        }
        None => return Err(format!("unknown struct '{name}' in struct literal")),
    };
    let mut named: Vec<(&str, &str)> = Vec::new();
    for entry in split_top_level(inner, b',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let parts = split_top_level(entry, b':');
        let [field, value] = parts.as_slice() else {
            return Err(format!(
                "struct literal '{name}' expects 'field: value' entries, found '{entry}'"
            ));
        };
        let (field, value) = (field.trim(), value.trim());
        if !fields.iter().any(|declared| declared.name == field) {
            return Err(format!("struct '{name}' has no field '{field}'"));
        }
        if named.iter().any(|(seen, _)| *seen == field) {
            return Err(format!(
                "struct literal '{name}' names field '{field}' more than once"
            ));
        }
        if reads_path(value, target) {
            return Err(format!(
                "struct literal assigned to '{target}' cannot read '{target}' in field '{field}'"
            ));
        }
        named.push((field, value));
    }
    for field in fields {
        let field_target = format!("{target}.{}", field.name);
        let value = named
            .iter()
            .find(|(seen, _)| *seen == field.name)
            .map(|(_, value)| *value);
        match (&field.kind, value) {
            (StructLiteralFieldKind::Struct(nested), Some(value)) => {
                match whole_struct_literal(value) {
                    Some((nested_name, nested_inner)) => expand_struct_literal_into(
                        &field_target,
                        nested_name,
                        nested_inner,
                        literals,
                        stores,
                    )?,
                    None => {
                        return Err(format!(
                            "field '{}' of struct literal '{name}' is a '{nested}'; give it a '{nested} {{ ... }}' literal",
                            field.name
                        ))
                    }
                }
            }
            (StructLiteralFieldKind::Struct(nested), None) => {
                expand_struct_literal_into(&field_target, nested, "", literals, stores)?
            }
            (_, Some(value)) => stores.push(format!("{field_target} = {value}")),
            (StructLiteralFieldKind::Scalar(default), None) => {
                stores.push(format!("{field_target} = {default}"))
            }
            (StructLiteralFieldKind::EnumWithoutDefaultMember(enum_name, value), None) => {
                return Err(format!(
                    "struct literal '{name}' must name field '{}': enum {enum_name} has no member with its default value {value}",
                    field.name
                ))
            }
            (StructLiteralFieldKind::Unsupported(type_name), None) => {
                return Err(format!(
                    "struct literal '{name}' must name field '{}' ({type_name}); a literal does not reset arrays or text",
                    field.name
                ))
            }
        }
    }
    Ok(())
}

fn slice_offset(source: &str, slice: &str) -> usize {
    (slice.as_ptr() as usize).saturating_sub(source.as_ptr() as usize)
}

#[cfg(test)]
pub(crate) fn parse_let_statement(
    statement_text: &str,
    type_table: &mut TypeTable,
) -> Result<SimpleStmt, String> {
    parse_let_statement_at(statement_text, type_table, 0)
}

fn parse_let_statement_at(
    statement_text: &str,
    type_table: &mut TypeTable,
    source_offset: usize,
) -> Result<SimpleStmt, String> {
    let after_let = statement_text
        .strip_prefix("let")
        .ok_or_else(|| format!("invalid let statement '{statement_text}'"))?;
    let mut cursor = skip_ascii_whitespace(after_let, 0);
    let (name, next) = parse_identifier(after_let, cursor)?;
    cursor = skip_ascii_whitespace(after_let, next);
    let (type_id, expression) = match after_let.as_bytes().get(cursor).copied() {
        Some(b':') => {
            cursor += 1;
            cursor = skip_ascii_whitespace(after_let, cursor);
            let (type_name, initializer) =
                split_type_annotation_and_initializer(after_let, cursor)?;
            let resolved_type_id = type_table.resolve_or_intern(type_name).map_err(|_| {
                format!(
                    "unsupported let type '{}' in statement '{}'",
                    type_name, statement_text
                )
            })?;
            let expression = if let Some(expression_text) = initializer {
                parse_value_expression_at(
                    expression_text,
                    source_offset.saturating_add(slice_offset(statement_text, expression_text)),
                )?
            } else {
                SimpleExpr::DefaultValue(resolved_type_id)
            };
            (Some(resolved_type_id), expression)
        }
        Some(b'=') => {
            cursor += 1;
            let expression_text = after_let[cursor..].trim();
            if expression_text.is_empty() {
                return Err(format!(
                    "missing expression in let statement '{}'",
                    statement_text
                ));
            }
            (
                None,
                parse_value_expression_at(
                    expression_text,
                    source_offset.saturating_add(slice_offset(statement_text, expression_text)),
                )?,
            )
        }
        _ => {
            return Err(format!(
                "invalid let statement '{}': expected ':' type annotation or '=' inferred initializer",
                statement_text
            ));
        }
    };
    Ok(SimpleStmt::Let {
        name: name.to_string(),
        type_id,
        expression,
    })
}

pub(crate) fn split_type_annotation_and_initializer<'a>(
    source: &'a str,
    type_start: usize,
) -> Result<(&'a str, Option<&'a str>), String> {
    if type_start >= source.len() {
        return Err("missing type annotation in let statement".to_string());
    }
    let bytes = source.as_bytes();
    let mut cursor = type_start;
    while cursor < bytes.len() {
        if bytes[cursor] == b'=' {
            let type_name = source[type_start..cursor].trim();
            if type_name.is_empty() {
                return Err("missing type annotation in let statement".to_string());
            }
            let initializer = source[cursor + 1..].trim();
            if initializer.is_empty() {
                return Err("missing expression in let statement".to_string());
            }
            return Ok((type_name, Some(initializer)));
        }
        cursor += 1;
    }
    let type_name = source[type_start..].trim();
    if type_name.is_empty() {
        return Err("missing type annotation in let statement".to_string());
    }
    Ok((type_name, None))
}

#[cfg(test)]
pub(crate) fn parse_assignment_statement(statement_text: &str) -> Result<SimpleStmt, String> {
    parse_assignment_statement_at(statement_text, 0)
}

fn parse_assignment_statement_at(
    statement_text: &str,
    source_offset: usize,
) -> Result<SimpleStmt, String> {
    let mut cursor = skip_ascii_whitespace(statement_text, 0);
    let (target, next) = parse_assignment_target_at(statement_text, cursor, source_offset)?;
    cursor = skip_ascii_whitespace(statement_text, next);
    let (op, op_width) = if statement_text
        .as_bytes()
        .get(cursor..cursor + 2)
        .is_some_and(|bytes| bytes == b"+=")
    {
        (AssignOp::Add, 2)
    } else if statement_text
        .as_bytes()
        .get(cursor..cursor + 2)
        .is_some_and(|bytes| bytes == b"-=")
    {
        (AssignOp::Sub, 2)
    } else if statement_text
        .as_bytes()
        .get(cursor..cursor + 2)
        .is_some_and(|bytes| bytes == b"*=")
    {
        (AssignOp::Mul, 2)
    } else if statement_text
        .as_bytes()
        .get(cursor..cursor + 2)
        .is_some_and(|bytes| bytes == b"/=")
    {
        (AssignOp::Div, 2)
    } else if statement_text
        .as_bytes()
        .get(cursor..cursor + 2)
        .is_some_and(|bytes| bytes == b"%=")
    {
        (AssignOp::Mod, 2)
    } else if statement_text
        .as_bytes()
        .get(cursor)
        .is_some_and(|byte| *byte == b'=')
    {
        (AssignOp::Set, 1)
    } else {
        return Err(format!(
            "unsupported assignment operator in statement '{}'",
            statement_text
        ));
    };
    cursor += op_width;
    let expression_text = statement_text[cursor..].trim();
    if expression_text.is_empty() {
        return Err(format!(
            "missing expression in assignment statement '{}'",
            statement_text
        ));
    }
    Ok(SimpleStmt::Assign {
        target,
        op,
        expression: parse_value_expression_at(
            expression_text,
            source_offset.saturating_add(slice_offset(statement_text, expression_text)),
        )?,
    })
}

#[cfg(test)]
pub(crate) fn parse_assignment_target(
    source: &str,
    cursor: usize,
) -> Result<(AssignTarget, usize), String> {
    parse_assignment_target_at(source, cursor, 0)
}

fn parse_assignment_target_at(
    source: &str,
    cursor: usize,
    source_offset: usize,
) -> Result<(AssignTarget, usize), String> {
    let (first, mut next) = parse_identifier(source, cursor)?;
    let mut collection_path = first.to_string();
    let mut index_expr: Option<SimpleExpr> = None;
    let mut nested_index: Option<SimpleExpr> = None;
    let mut suffix = String::new();

    loop {
        next = skip_ascii_whitespace(source, next);
        let Some(byte) = source.as_bytes().get(next).copied() else {
            break;
        };
        if byte == b'.' {
            if nested_index.is_some() {
                return Err(format!(
                    "field access after a second collection index is unsupported in assignment target near '{}'",
                    snippet_from(source, next)
                ));
            }
            next += 1;
            next = skip_ascii_whitespace(source, next);
            let (segment, after_segment) = parse_identifier(source, next)?;
            if index_expr.is_none() {
                collection_path.push('.');
                collection_path.push_str(segment);
            } else {
                if !suffix.is_empty() {
                    suffix.push('.');
                }
                suffix.push_str(segment);
            }
            next = after_segment;
            continue;
        }
        if byte == b'[' {
            if index_expr.is_some() && (nested_index.is_some() || suffix.is_empty()) {
                return Err(format!(
                    "second collection index requires one field path in assignment target near '{}'",
                    snippet_from(source, next)
                ));
            }
            let close = find_matching_delimiter(source, next, b'[', b']').ok_or_else(|| {
                format!(
                    "missing closing ']' in assignment target near '{}'",
                    snippet_from(source, next)
                )
            })?;
            let index_text = source[next + 1..close].trim();
            if index_text.is_empty() {
                return Err(format!(
                    "empty index expression in assignment target near '{}'",
                    snippet_from(source, next)
                ));
            }
            let expression = parse_simple_expression_at(
                index_text,
                source_offset
                    .saturating_add(next + 1)
                    .saturating_add(slice_offset(&source[next + 1..close], index_text)),
            )?;
            if let Some(const_i64) = eval_const_i64(&expression) {
                if const_i64 < 0 {
                    return Err(
                        "negative collection indices are unsupported (use .length/.max_length)"
                            .to_string(),
                    );
                }
            }
            if index_expr.is_some() {
                nested_index = Some(expression);
            } else {
                index_expr = Some(expression);
            }
            next = close + 1;
            continue;
        }
        break;
    }

    if let Some(index) = index_expr {
        Ok((
            AssignTarget::IndexedPath {
                collection_path,
                index,
                suffix,
                nested_index,
            },
            next,
        ))
    } else {
        Ok((assign_target_from_path(collection_path), next))
    }
}

#[cfg(test)]
pub(crate) fn parse_from_conversion_statement(statement_text: &str) -> Result<SimpleStmt, String> {
    parse_from_conversion_statement_at(statement_text, 0)
}

fn parse_from_conversion_statement_at(
    statement_text: &str,
    source_offset: usize,
) -> Result<SimpleStmt, String> {
    let trimmed = statement_text.trim();
    let marker_i32 = ".from_i32(";
    let marker_f32 = ".from_f32(";
    let marker_f64 = ".from_f64(";
    let (marker_pos, marker, kind) = if let Some(pos) = trimmed.find(marker_i32) {
        (pos, marker_i32, ConversionKind::FromI32)
    } else if let Some(pos) = trimmed.find(marker_f32) {
        (pos, marker_f32, ConversionKind::FromF32)
    } else if let Some(pos) = trimmed.find(marker_f64) {
        (pos, marker_f64, ConversionKind::FromF64)
    } else {
        return Err(format!(
            "unsupported conversion statement '{}': expected from_i32, from_f32, or from_f64",
            statement_text
        ));
    };

    let target_text = trimmed[..marker_pos].trim();
    if target_text.is_empty() {
        return Err(format!(
            "missing conversion target in statement '{}'",
            statement_text
        ));
    }

    let open = marker_pos + marker.len() - 1;
    let close = find_matching_delimiter(trimmed, open, b'(', b')')
        .ok_or_else(|| format!("missing ')' in conversion statement '{statement_text}'"))?;
    let arg_text = trimmed[open + 1..close].trim();
    if arg_text.is_empty() {
        return Err(format!(
            "missing source expression in conversion statement '{}'",
            statement_text
        ));
    }
    let source = parse_simple_expression_at(
        arg_text,
        source_offset.saturating_add(slice_offset(statement_text, arg_text)),
    )?;
    let method_start = source_offset
        .saturating_add(slice_offset(statement_text, trimmed))
        .saturating_add(marker_pos + 1);
    let method_end = method_start.saturating_add(marker.len().saturating_sub(2));
    let method_span = u32::try_from(method_start)
        .ok()
        .zip(u32::try_from(method_end).ok())
        .map(|(start, end)| start..end)
        .ok_or_else(|| "conversion method source span exceeds supported range".to_string())?;
    let trailing = trimmed[close + 1..].trim();
    if !trailing.is_empty() {
        return Err(format!(
            "unexpected trailing tokens in conversion statement '{}'",
            statement_text
        ));
    }
    let (target, next) = parse_assignment_target_at(
        target_text,
        0,
        source_offset.saturating_add(slice_offset(statement_text, target_text)),
    )?;
    if skip_ascii_whitespace(target_text, next) != target_text.len() {
        return Err(format!(
            "unsupported conversion target '{}' in statement '{}'",
            target_text, statement_text
        ));
    }
    Ok(SimpleStmt::Convert {
        target,
        kind,
        method_span,
        source,
    })
}

#[cfg(test)]
pub(crate) fn parse_call_statement(statement_text: &str) -> Result<SimpleStmt, String> {
    parse_call_statement_at(statement_text, 0)
}

fn parse_call_statement_at(
    statement_text: &str,
    source_offset: usize,
) -> Result<SimpleStmt, String> {
    let expression = parse_value_expression_at(statement_text, source_offset)?;
    if matches!(expression, SimpleExpr::Call { .. }) {
        Ok(SimpleStmt::Expr(expression))
    } else {
        Err(format!(
            "unsupported expression statement '{}': expected call expression",
            statement_text
        ))
    }
}

#[cfg(test)]
pub(crate) fn parse_return_statement(statement_text: &str) -> Result<SimpleStmt, String> {
    parse_return_statement_at(statement_text, 0)
}

fn parse_return_statement_at(
    statement_text: &str,
    source_offset: usize,
) -> Result<SimpleStmt, String> {
    let after_return = statement_text
        .strip_prefix("return")
        .ok_or_else(|| format!("invalid return statement '{statement_text}'"))?;
    let expression_text = after_return.trim();
    if expression_text.is_empty() {
        return Ok(SimpleStmt::ReturnVoid);
    }
    Ok(SimpleStmt::Return(parse_value_expression_at(
        expression_text,
        source_offset.saturating_add(slice_offset(statement_text, expression_text)),
    )?))
}

pub(crate) fn parse_continue_statement(statement_text: &str) -> Result<SimpleStmt, String> {
    if statement_text.trim() != "continue" {
        return Err(format!(
            "invalid continue statement '{}': expected bare continue",
            statement_text
        ));
    }
    Ok(SimpleStmt::Continue)
}

fn parse_for_statement_at(
    source: &str,
    start: usize,
    type_table: &mut TypeTable,
    source_offset: usize,
    literals: &StructLiteralCatalog,
) -> Result<(SimpleStmt, DebugStatement, usize), String> {
    let mut cursor = start + "for".len();
    cursor = skip_ascii_whitespace_and_comments(source, cursor);
    cursor = expect_byte(source, cursor, b'(', "'(' after for")?;
    let header_open = cursor - 1;
    let header_close = find_matching_delimiter(source, header_open, b'(', b')')
        .ok_or_else(|| "missing ')' for for-header".to_string())?;
    let header = &source[header_open + 1..header_close];
    let header_ranges = split_for_header_ranges(header)?;
    let segment = |range: &std::ops::Range<usize>| header[range.clone()].trim();
    let init_text = segment(&header_ranges[0]);
    let condition_text = segment(&header_ranges[1]);
    let step_text = segment(&header_ranges[2]);
    if init_text.is_empty() || condition_text.is_empty() || step_text.is_empty() {
        return Err(format!(
            "for header must include init, condition, and step: '{}'",
            header
        ));
    }

    let header_source_offset = source_offset.saturating_add(header_open + 1);
    let expression_offset = |range: &std::ops::Range<usize>, expression: &str| {
        header_source_offset
            .saturating_add(range.start)
            .saturating_add(slice_offset(&header[range.clone()], expression))
    };
    let init = parse_for_control_segment_at(
        init_text,
        type_table,
        expression_offset(&header_ranges[0], init_text),
    )?;
    let condition = parse_simple_condition_at(
        condition_text,
        expression_offset(&header_ranges[1], condition_text),
    )?;
    let step = parse_for_control_segment_at(
        step_text,
        type_table,
        expression_offset(&header_ranges[2], step_text),
    )?;

    cursor = skip_ascii_whitespace_and_comments(source, header_close + 1);
    cursor = expect_byte(source, cursor, b'{', "'{' after for header")?;
    let body_open = cursor - 1;
    let body_close = find_matching_delimiter(source, body_open, b'{', b'}')
        .ok_or_else(|| "missing '}' for for body".to_string())?;
    let body_block = &source[body_open..=body_close];
    let parsed_body = parse_simple_statements_with_debug_at(
        body_block,
        type_table,
        source_offset.saturating_add(body_open),
        literals,
    )?;
    let next_cursor = body_close + 1;

    let debug = debug_statement(source_offset, start, parsed_body.debug_statements)?;
    Ok((
        SimpleStmt::For {
            init: Box::new(init),
            condition,
            step: Box::new(step),
            body_statements: parsed_body.statements,
        },
        debug,
        next_cursor,
    ))
}

#[cfg(test)]
pub(crate) fn parse_for_control_segment(
    segment_text: &str,
    type_table: &mut TypeTable,
) -> Result<SimpleStmt, String> {
    parse_for_control_segment_at(segment_text, type_table, 0)
}

fn parse_for_control_segment_at(
    segment_text: &str,
    type_table: &mut TypeTable,
    source_offset: usize,
) -> Result<SimpleStmt, String> {
    let trimmed = segment_text.trim();
    if trimmed.is_empty() {
        return Ok(SimpleStmt::Noop);
    }
    if starts_with_keyword(trimmed, 0, "let") {
        return parse_let_statement_at(
            trimmed,
            type_table,
            source_offset.saturating_add(slice_offset(segment_text, trimmed)),
        );
    }
    if trimmed.contains(".from_i32(")
        || trimmed.contains(".from_f32(")
        || trimmed.contains(".from_f64(")
    {
        return parse_from_conversion_statement_at(
            trimmed,
            source_offset.saturating_add(slice_offset(segment_text, trimmed)),
        );
    }
    if looks_like_assignment(trimmed, 0) {
        return parse_assignment_statement_at(
            trimmed,
            source_offset.saturating_add(slice_offset(segment_text, trimmed)),
        );
    }
    if let Ok(call_statement) = parse_call_statement_at(
        trimmed,
        source_offset.saturating_add(slice_offset(segment_text, trimmed)),
    ) {
        return Ok(call_statement);
    }
    Err(format!(
        "unsupported for-loop control segment '{}'",
        trimmed
    ))
}

fn parse_foreach_statement_at(
    source: &str,
    start: usize,
    type_table: &mut TypeTable,
    source_offset: usize,
    literals: &StructLiteralCatalog,
) -> Result<(SimpleStmt, DebugStatement, usize), String> {
    let mut cursor = start + "foreach".len();
    cursor = skip_ascii_whitespace_and_comments(source, cursor);
    cursor = expect_byte(source, cursor, b'(', "'(' after foreach")?;
    let header_open = cursor - 1;
    let header_close = find_matching_delimiter(source, header_open, b'(', b')')
        .ok_or_else(|| "missing ')' for foreach-header".to_string())?;
    let header = source[header_open + 1..header_close].trim();
    if !starts_with_keyword(header, 0, "let") {
        return Err(format!(
            "foreach header must start with 'let': '{}'",
            header
        ));
    }
    let header_body = header
        .strip_prefix("let")
        .ok_or_else(|| format!("invalid foreach header '{}'", header))?;
    let mut header_cursor = skip_ascii_whitespace(header_body, 0);
    let (first_identifier, next) = parse_identifier(header_body, header_cursor)?;
    header_cursor = skip_ascii_whitespace(header_body, next);

    let mut item_name = first_identifier.to_string();
    let mut index_name: Option<String> = None;
    if header_body.as_bytes().get(header_cursor).copied() == Some(b',') {
        header_cursor += 1;
        header_cursor = skip_ascii_whitespace(header_body, header_cursor);
        let (second_identifier, next) = parse_identifier(header_body, header_cursor)?;
        item_name = first_identifier.to_string();
        index_name = Some(second_identifier.to_string());
        header_cursor = skip_ascii_whitespace(header_body, next);
    }
    if !starts_with_keyword(header_body, header_cursor, "in") {
        return Err(format!(
            "foreach header must include 'in <collection>' segment: '{}'",
            header
        ));
    }
    header_cursor += "in".len();
    header_cursor = skip_ascii_whitespace(header_body, header_cursor);
    let (collection_path, next) = parse_identifier_path(header_body, header_cursor)?;
    header_cursor = skip_ascii_whitespace(header_body, next);
    if header_cursor != header_body.len() {
        return Err(format!(
            "unexpected trailing tokens in foreach header '{}'",
            header
        ));
    }

    cursor = skip_ascii_whitespace_and_comments(source, header_close + 1);
    cursor = expect_byte(source, cursor, b'{', "'{' after foreach header")?;
    let body_open = cursor - 1;
    let body_close = find_matching_delimiter(source, body_open, b'{', b'}')
        .ok_or_else(|| "missing '}' for foreach body".to_string())?;
    let body_block = &source[body_open..=body_close];
    let parsed_body = parse_simple_statements_with_debug_at(
        body_block,
        type_table,
        source_offset.saturating_add(body_open),
        literals,
    )?;
    let next_cursor = body_close + 1;

    let debug = debug_statement(source_offset, start, parsed_body.debug_statements)?;
    Ok((
        SimpleStmt::Foreach {
            item_name,
            index_name,
            collection_path,
            body_statements: parsed_body.statements,
        },
        debug,
        next_cursor,
    ))
}

fn parse_if_statement_at(
    source: &str,
    start: usize,
    type_table: &mut TypeTable,
    source_offset: usize,
    literals: &StructLiteralCatalog,
) -> Result<(SimpleStmt, DebugStatement, usize), String> {
    let mut cursor = start + "if".len();
    cursor = skip_ascii_whitespace_and_comments(source, cursor);
    cursor = expect_byte(source, cursor, b'(', "'(' after if")?;
    let condition_open = cursor - 1;
    let condition_close = find_matching_delimiter(source, condition_open, b'(', b')')
        .ok_or_else(|| "missing ')' for if condition".to_string())?;
    let condition_source = &source[condition_open + 1..condition_close];
    let condition_text = condition_source.trim();
    if condition_text.is_empty() {
        return Err("if condition expression cannot be empty".to_string());
    }
    let condition = parse_simple_condition_at(
        condition_text,
        source_offset
            .saturating_add(condition_open + 1)
            .saturating_add(slice_offset(condition_source, condition_text)),
    )?;

    cursor = skip_ascii_whitespace_and_comments(source, condition_close + 1);
    cursor = expect_byte(source, cursor, b'{', "'{' after if condition")?;
    let then_open = cursor - 1;
    let then_close = find_matching_delimiter(source, then_open, b'{', b'}')
        .ok_or_else(|| "missing '}' for if body".to_string())?;
    let then_block = &source[then_open..=then_close];
    let parsed_then = parse_simple_statements_with_debug_at(
        then_block,
        type_table,
        source_offset.saturating_add(then_open),
        literals,
    )?;
    let mut next_cursor = then_close + 1;
    let mut else_statements: Option<Vec<SimpleStmt>> = None;
    let mut children = parsed_then.debug_statements;

    let else_cursor = skip_ascii_whitespace_and_comments(source, next_cursor);
    if starts_with_keyword(source, else_cursor, "else") {
        let mut cursor = else_cursor + "else".len();
        cursor = skip_ascii_whitespace_and_comments(source, cursor);
        if starts_with_keyword(source, cursor, "if") {
            let (else_if_statement, else_if_debug, after_else_if) =
                parse_if_statement_at(source, cursor, type_table, source_offset, literals)?;
            else_statements = Some(vec![else_if_statement]);
            children.push(else_if_debug);
            next_cursor = after_else_if;
        } else {
            cursor = expect_byte(source, cursor, b'{', "'{' after else")?;
            let else_open = cursor - 1;
            let else_close = find_matching_delimiter(source, else_open, b'{', b'}')
                .ok_or_else(|| "missing '}' for else body".to_string())?;
            let else_block = &source[else_open..=else_close];
            let parsed_else = parse_simple_statements_with_debug_at(
                else_block,
                type_table,
                source_offset.saturating_add(else_open),
                literals,
            )?;
            else_statements = Some(parsed_else.statements);
            children.extend(parsed_else.debug_statements);
            next_cursor = else_close + 1;
        }
    }

    let debug = debug_statement(source_offset, start, children)?;
    Ok((
        SimpleStmt::If {
            condition,
            then_statements: parsed_then.statements,
            else_statements,
        },
        debug,
        next_cursor,
    ))
}

#[cfg(test)]
pub(crate) fn parse_simple_condition(condition_text: &str) -> Result<SimpleCondition, String> {
    Ok(parse_expression(condition_text.trim())?.into_condition())
}

fn parse_simple_condition_at(
    condition_text: &str,
    source_offset: usize,
) -> Result<SimpleCondition, String> {
    let leading = condition_text.len() - condition_text.trim_start().len();
    Ok(
        parse_expression_at(condition_text.trim(), source_offset.saturating_add(leading))?
            .into_condition(),
    )
}

pub(crate) fn skip_ascii_whitespace(source: &str, mut cursor: usize) -> usize {
    while cursor < source.len() && source.as_bytes()[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    cursor
}

pub(crate) fn skip_ascii_whitespace_and_comments(source: &str, mut cursor: usize) -> usize {
    loop {
        cursor = skip_ascii_whitespace(source, cursor);
        let bytes = source.as_bytes();
        if cursor + 1 < bytes.len() && bytes[cursor] == b'/' && bytes[cursor + 1] == b'/' {
            cursor += 2;
            while cursor < bytes.len() && bytes[cursor] != b'\n' {
                cursor += 1;
            }
            continue;
        }
        if cursor + 1 < bytes.len() && bytes[cursor] == b'/' && bytes[cursor + 1] == b'*' {
            cursor += 2;
            let mut closed = false;
            while cursor + 1 < bytes.len() {
                if bytes[cursor] == b'*' && bytes[cursor + 1] == b'/' {
                    cursor += 2;
                    closed = true;
                    break;
                }
                cursor += 1;
            }
            if !closed {
                return bytes.len();
            }
            continue;
        }
        return cursor;
    }
}

pub(crate) fn starts_with_keyword(source: &str, cursor: usize, keyword: &str) -> bool {
    let Some(tail) = source.get(cursor..) else {
        return false;
    };
    if !tail.starts_with(keyword) {
        return false;
    }
    let end = cursor + keyword.len();
    if end >= source.len() {
        return true;
    }
    !source.as_bytes()[end].is_ascii_alphanumeric() && source.as_bytes()[end] != b'_'
}

pub(crate) fn looks_like_assignment(source: &str, cursor: usize) -> bool {
    let bytes = source.as_bytes();
    if cursor >= bytes.len() {
        return false;
    }
    if !bytes[cursor].is_ascii_alphabetic() && bytes[cursor] != b'_' {
        return false;
    }
    let mut index = cursor;
    let mut paren_depth = 0i32;
    let mut bracket_depth = 0i32;
    while index < bytes.len() {
        match bytes[index] {
            b'(' => paren_depth += 1,
            b')' => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return false;
                }
            }
            b'[' => bracket_depth += 1,
            b']' => {
                bracket_depth -= 1;
                if bracket_depth < 0 {
                    return false;
                }
            }
            b';' if paren_depth == 0 && bracket_depth == 0 => return false,
            b'=' if paren_depth == 0 && bracket_depth == 0 => {
                if index + 1 < bytes.len() && bytes[index + 1] == b'=' {
                    return false;
                }
                return true;
            }
            _ => {}
        }
        index += 1;
    }
    false
}

pub(crate) fn looks_like_from_conversion_statement(source: &str, cursor: usize) -> bool {
    // A receiver method call on the right side of an assignment is an ordinary
    // expression. Leave it to the assignment parser instead of interpreting
    // the left side as the receiver-conversion target.
    if looks_like_assignment(source, cursor) {
        return false;
    }
    let Ok(semicolon) = find_statement_terminator(source, cursor) else {
        return false;
    };
    let tail = source.get(cursor..semicolon).unwrap_or_default().trim();
    let Some(dot_pos) = tail.find(".from_") else {
        return false;
    };
    if dot_pos == 0 {
        return false;
    }
    let prefix = tail[..dot_pos].trim();
    if prefix.is_empty() {
        return false;
    }
    let first = prefix.as_bytes()[0];
    if !first.is_ascii_alphabetic() && first != b'_' {
        return false;
    }
    let method_tail = &tail[dot_pos..];
    method_tail.starts_with(".from_i32(")
        || method_tail.starts_with(".from_f32(")
        || method_tail.starts_with(".from_f64(")
}

pub(crate) fn looks_like_call_statement(source: &str, cursor: usize) -> bool {
    let Ok(semicolon) = find_statement_terminator(source, cursor) else {
        return false;
    };
    let statement_text = source.get(cursor..semicolon).unwrap_or_default().trim();
    if statement_text.is_empty() {
        return false;
    }
    let Ok(expression) = parse_simple_expression(statement_text) else {
        return false;
    };
    matches!(expression, SimpleExpr::Call { .. })
}

#[cfg(test)]
pub(crate) fn split_for_header(header: &str) -> Result<[String; 3], String> {
    let ranges = split_for_header_ranges(header)?;
    Ok(ranges.map(|range| header[range].to_string()))
}

fn split_for_header_ranges(header: &str) -> Result<[std::ops::Range<usize>; 3], String> {
    let mut parts: Vec<std::ops::Range<usize>> = Vec::new();
    let bytes = header.as_bytes();
    let mut depth = 0i32;
    let mut segment_start = 0usize;
    let mut index = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while index < bytes.len() {
        if in_string {
            if escaped {
                escaped = false;
                index += 1;
                continue;
            }
            if bytes[index] == b'\\' {
                escaped = true;
                index += 1;
                continue;
            }
            if bytes[index] == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'/' {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
            index += 2;
            while index + 1 < bytes.len() {
                if bytes[index] == b'*' && bytes[index + 1] == b'/' {
                    index += 2;
                    break;
                }
                index += 1;
            }
            continue;
        }
        match bytes[index] {
            b'"' => in_string = true,
            b'(' => depth += 1,
            b')' => depth -= 1,
            b';' if depth == 0 => {
                parts.push(segment_start..index);
                segment_start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    parts.push(segment_start..header.len());
    if parts.len() != 3 {
        return Err(format!(
            "for header must contain exactly 3 segments separated by ';': '{}'",
            header
        ));
    }
    Ok([parts.remove(0), parts.remove(0), parts.remove(0)])
}

pub(crate) fn find_statement_terminator(source: &str, start: usize) -> Result<usize, String> {
    let bytes = source.as_bytes();
    let mut paren_depth = 0i32;
    let mut brace_depth = 0i32;
    let mut bracket_depth = 0i32;
    let mut index = start;
    let mut in_string = false;
    let mut escaped = false;
    while index < bytes.len() {
        if in_string {
            let byte = bytes[index];
            if escaped {
                escaped = false;
                index += 1;
                continue;
            }
            if byte == b'\\' {
                escaped = true;
                index += 1;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'/' {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
            index += 2;
            let mut closed = false;
            while index + 1 < bytes.len() {
                if bytes[index] == b'*' && bytes[index + 1] == b'/' {
                    index += 2;
                    closed = true;
                    break;
                }
                index += 1;
            }
            if !closed {
                return Err(format!(
                    "unterminated block comment near '{}'",
                    snippet_from(source, start)
                ));
            }
            continue;
        }
        match bytes[index] {
            b'"' => in_string = true,
            b'(' => paren_depth += 1,
            b')' => paren_depth -= 1,
            b'{' => brace_depth += 1,
            b'}' => brace_depth -= 1,
            b'[' => bracket_depth += 1,
            b']' => bracket_depth -= 1,
            b';' if paren_depth == 0 && brace_depth == 0 && bracket_depth == 0 => return Ok(index),
            _ => {}
        }
        index += 1;
    }
    Err(format!(
        "missing ';' terminator near '{}'",
        snippet_from(source, start)
    ))
}

pub(crate) fn find_matching_delimiter(
    source: &str,
    open_index: usize,
    open: u8,
    close: u8,
) -> Option<usize> {
    let bytes = source.as_bytes();
    if bytes.get(open_index).copied() != Some(open) {
        return None;
    }
    let mut depth = 0i32;
    let mut index = open_index;
    let mut in_string = false;
    let mut escaped = false;
    while index < bytes.len() {
        if in_string {
            let byte = bytes[index];
            if escaped {
                escaped = false;
                index += 1;
                continue;
            }
            if byte == b'\\' {
                escaped = true;
                index += 1;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'/' {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
            index += 2;
            let mut closed = false;
            while index + 1 < bytes.len() {
                if bytes[index] == b'*' && bytes[index + 1] == b'/' {
                    index += 2;
                    closed = true;
                    break;
                }
                index += 1;
            }
            if !closed {
                return None;
            }
            continue;
        }
        let byte = bytes[index];
        if byte == b'"' {
            in_string = true;
        } else if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
        index += 1;
    }
    None
}

pub(crate) fn expect_byte(
    source: &str,
    cursor: usize,
    expected: u8,
    context: &str,
) -> Result<usize, String> {
    if cursor >= source.len() || source.as_bytes()[cursor] != expected {
        return Err(format!(
            "expected {} near '{}'",
            context,
            snippet_from(source, cursor)
        ));
    }
    Ok(cursor + 1)
}

pub(crate) fn parse_identifier(source: &str, cursor: usize) -> Result<(&str, usize), String> {
    let bytes = source.as_bytes();
    if cursor >= bytes.len() {
        return Err("expected identifier but reached end of statement".to_string());
    }
    let start_byte = bytes[cursor];
    if !start_byte.is_ascii_alphabetic() && start_byte != b'_' {
        return Err(format!(
            "expected identifier near '{}'",
            snippet_from(source, cursor)
        ));
    }
    let mut end = cursor + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    Ok((&source[cursor..end], end))
}

pub(crate) fn parse_identifier_path(
    source: &str,
    cursor: usize,
) -> Result<(String, usize), String> {
    let (first, mut next) = parse_identifier(source, cursor)?;
    let mut path = first.to_string();
    loop {
        next = skip_ascii_whitespace(source, next);
        if source.as_bytes().get(next).copied() != Some(b'.') {
            break;
        }
        next += 1;
        next = skip_ascii_whitespace(source, next);
        let (segment, after_segment) = parse_identifier(source, next)?;
        path.push('.');
        path.push_str(segment);
        next = after_segment;
    }
    Ok((path, next))
}

pub(crate) fn assign_target_from_path(path: String) -> AssignTarget {
    if path.contains('.') {
        AssignTarget::GlobalPath(path)
    } else {
        AssignTarget::Local(path)
    }
}

pub(crate) fn snippet_from(source: &str, cursor: usize) -> String {
    source
        .get(cursor..)
        .unwrap_or_default()
        .chars()
        .take(24)
        .collect()
}

pub(crate) fn parse_simple_expression(expression: &str) -> Result<SimpleExpr, String> {
    parse_simple_expression_at(expression, 0)
}

fn parse_simple_expression_at(
    expression: &str,
    source_offset: usize,
) -> Result<SimpleExpr, String> {
    parse_expression_at(expression, source_offset)?.into_value()
}

#[cfg(test)]
pub(crate) fn parse_value_expression(expression: &str) -> Result<SimpleExpr, String> {
    parse_value_expression_at(expression, 0)
}

pub(crate) fn parse_value_expression_at(
    expression: &str,
    source_offset: usize,
) -> Result<SimpleExpr, String> {
    parse_expression_at(expression, source_offset)?.into_expression()
}

#[cfg(test)]
fn parse_expression(expression: &str) -> Result<ParsedExpression, String> {
    parse_expression_at(expression, 0)
}

fn parse_expression_at(expression: &str, source_offset: usize) -> Result<ParsedExpression, String> {
    let tokens = tokenize_simple_expression_at(expression, source_offset)?;
    let mut parser = ExprParser {
        tokens: &tokens,
        cursor: 0,
    };
    let parsed = parser.parse_precedence(0)?;
    if parser.cursor != parser.tokens.len() {
        return Err(format!(
            "unexpected trailing tokens in expression '{}'",
            expression
        ));
    }
    Ok(parsed)
}

#[derive(Debug, Clone, PartialEq)]
enum ParsedExpression {
    Value(SimpleExpr),
    Condition(SimpleCondition),
}

impl ParsedExpression {
    fn into_value(self) -> Result<SimpleExpr, String> {
        match self {
            Self::Value(expression) => Ok(expression),
            Self::Condition(_) => Err("condition cannot be used in a scalar expression".into()),
        }
    }

    fn into_expression(self) -> Result<SimpleExpr, String> {
        Ok(match self {
            Self::Value(expression) => expression,
            Self::Condition(condition) => SimpleExpr::Condition(Box::new(condition)),
        })
    }

    fn into_condition(self) -> SimpleCondition {
        match self {
            Self::Value(expression) => SimpleCondition::Expr(expression),
            Self::Condition(condition) => condition,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InfixOperator {
    Binary(ExprBinaryOp),
    Compare(ComparisonOp),
    And,
    Or,
}

impl InfixOperator {
    fn precedence(self) -> u8 {
        match self {
            Self::Binary(operator) => operator.precedence(),
            Self::Compare(
                ComparisonOp::Lt | ComparisonOp::Le | ComparisonOp::Gt | ComparisonOp::Ge,
            ) => 70,
            Self::Compare(ComparisonOp::Eq | ComparisonOp::Ne) => 65,
            Self::And => 30,
            Self::Or => 20,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ExprToken {
    Int(i64),
    Float(f64),
    StringLiteral(String),
    Identifier {
        name: String,
        source_span: std::ops::Range<u32>,
    },
    Operator(ExprBinaryOp),
    Compare(ComparisonOp),
    LogicalNot,
    BitwiseNot,
    LogicalAnd,
    LogicalOr,
    Comma,
    ColonColon,
    Dot,
    Less,
    Greater,
    LBracket,
    RBracket,
    LParen,
    RParen,
}

pub(crate) fn tokenize_simple_expression(expression: &str) -> Result<Vec<ExprToken>, String> {
    tokenize_simple_expression_at(expression, 0)
}

fn tokenize_simple_expression_at(
    expression: &str,
    source_offset: usize,
) -> Result<Vec<ExprToken>, String> {
    let bytes = expression.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'/' && index + 1 < bytes.len() {
            let next = bytes[index + 1];
            if next == b'/' {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
                continue;
            }
            if next == b'*' {
                index += 2;
                let mut closed = false;
                while index + 1 < bytes.len() {
                    if bytes[index] == b'*' && bytes[index + 1] == b'/' {
                        index += 2;
                        closed = true;
                        break;
                    }
                    index += 1;
                }
                if !closed {
                    return Err(format!(
                        "unterminated block comment in expression '{}'",
                        expression
                    ));
                }
                continue;
            }
        }
        if byte == b'"' {
            index += 1;
            let mut literal = String::new();
            let mut closed = false;
            while index < bytes.len() {
                let current = bytes[index];
                if current == b'\\' {
                    index += 1;
                    if index >= bytes.len() {
                        return Err(format!(
                            "unterminated escape sequence in string literal '{}'",
                            expression
                        ));
                    }
                    let escaped = bytes[index];
                    let decoded = match escaped {
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'0' => '\0',
                        b'\\' => '\\',
                        b'"' => '"',
                        _ => {
                            return Err(format!(
                                "unsupported escape sequence '\\{}' in expression '{}'",
                                escaped as char, expression
                            ));
                        }
                    };
                    literal.push(decoded);
                    index += 1;
                    continue;
                }
                if current == b'"' {
                    index += 1;
                    closed = true;
                    break;
                }
                let Some(next_char) = expression[index..].chars().next() else {
                    return Err(format!(
                        "unterminated string literal in expression '{}'",
                        expression
                    ));
                };
                literal.push(next_char);
                index += next_char.len_utf8();
            }
            if !closed {
                return Err(format!(
                    "unterminated string literal in expression '{}'",
                    expression
                ));
            }
            tokens.push(ExprToken::StringLiteral(literal));
            continue;
        }
        if byte.is_ascii_digit() {
            let start = index;
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                index += 1;
            }
            if index < bytes.len()
                && bytes[index] == b'.'
                && index + 1 < bytes.len()
                && bytes[index + 1].is_ascii_digit()
            {
                index += 1;
                while index < bytes.len() && bytes[index].is_ascii_digit() {
                    index += 1;
                }
                let text = &expression[start..index];
                let value = text
                    .parse::<f64>()
                    .map_err(|error| format!("invalid float literal '{text}': {error}"))?;
                tokens.push(ExprToken::Float(value));
            } else {
                let text = &expression[start..index];
                let value = text
                    .parse::<i64>()
                    .map_err(|error| format!("invalid integer literal '{text}': {error}"))?;
                tokens.push(ExprToken::Int(value));
            }
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = index;
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            tokens.push(ExprToken::Identifier {
                name: expression[start..index].to_string(),
                source_span: u32::try_from(source_offset.saturating_add(start))
                    .map_err(|_| "call source offset exceeds u32".to_string())?
                    ..u32::try_from(source_offset.saturating_add(index))
                        .map_err(|_| "call source offset exceeds u32".to_string())?,
            });
            continue;
        }
        match byte {
            b'+' | b'-' | b'*' | b'/' | b'%' => {
                let operator = match byte {
                    b'+' => ExprBinaryOp::Add,
                    b'-' => ExprBinaryOp::Subtract,
                    b'*' => ExprBinaryOp::Multiply,
                    b'/' => ExprBinaryOp::Divide,
                    b'%' => ExprBinaryOp::Remainder,
                    _ => unreachable!(),
                };
                tokens.push(ExprToken::Operator(operator));
                index += 1;
            }
            b'&' if index + 1 < bytes.len() && bytes[index + 1] == b'&' => {
                tokens.push(ExprToken::LogicalAnd);
                index += 2;
            }
            b'&' => {
                tokens.push(ExprToken::Operator(ExprBinaryOp::BitAnd));
                index += 1;
            }
            b'|' if index + 1 < bytes.len() && bytes[index + 1] == b'|' => {
                tokens.push(ExprToken::LogicalOr);
                index += 2;
            }
            b'|' => {
                tokens.push(ExprToken::Operator(ExprBinaryOp::BitOr));
                index += 1;
            }
            b'^' => {
                tokens.push(ExprToken::Operator(ExprBinaryOp::BitXor));
                index += 1;
            }
            b'~' => {
                tokens.push(ExprToken::BitwiseNot);
                index += 1;
            }
            b'!' if index + 1 < bytes.len() && bytes[index + 1] == b'=' => {
                tokens.push(ExprToken::Compare(ComparisonOp::Ne));
                index += 2;
            }
            b'!' => {
                tokens.push(ExprToken::LogicalNot);
                index += 1;
            }
            b'=' if index + 1 < bytes.len() && bytes[index + 1] == b'=' => {
                tokens.push(ExprToken::Compare(ComparisonOp::Eq));
                index += 2;
            }
            b'<' if index + 1 < bytes.len() && bytes[index + 1] == b'<' => {
                tokens.push(ExprToken::Operator(ExprBinaryOp::ShiftLeft));
                index += 2;
            }
            b'<' if index + 1 < bytes.len() && bytes[index + 1] == b'=' => {
                tokens.push(ExprToken::Compare(ComparisonOp::Le));
                index += 2;
            }
            b',' => {
                tokens.push(ExprToken::Comma);
                index += 1;
            }
            b':' if index + 1 < bytes.len() && bytes[index + 1] == b':' => {
                tokens.push(ExprToken::ColonColon);
                index += 2;
            }
            b'.' => {
                tokens.push(ExprToken::Dot);
                index += 1;
            }
            b'<' => {
                tokens.push(ExprToken::Less);
                index += 1;
            }
            b'>' if index + 1 < bytes.len() && bytes[index + 1] == b'>' => {
                tokens.push(ExprToken::Operator(ExprBinaryOp::ShiftRight));
                index += 2;
            }
            b'>' if index + 1 < bytes.len() && bytes[index + 1] == b'=' => {
                tokens.push(ExprToken::Compare(ComparisonOp::Ge));
                index += 2;
            }
            b'>' => {
                tokens.push(ExprToken::Greater);
                index += 1;
            }
            b'(' => {
                tokens.push(ExprToken::LParen);
                index += 1;
            }
            b')' => {
                tokens.push(ExprToken::RParen);
                index += 1;
            }
            b'[' => {
                tokens.push(ExprToken::LBracket);
                index += 1;
            }
            b']' => {
                tokens.push(ExprToken::RBracket);
                index += 1;
            }
            _ => {
                return Err(format!(
                    "unsupported token '{}' in return expression '{}'",
                    byte as char, expression
                ));
            }
        }
    }
    Ok(tokens)
}

pub(crate) struct ExprParser<'a> {
    tokens: &'a [ExprToken],
    cursor: usize,
}

impl ExprParser<'_> {
    fn parse_precedence(&mut self, min_precedence: u8) -> Result<ParsedExpression, String> {
        let mut lhs = self.parse_primary()?;
        while let Some((operator, precedence)) = self.peek_infix_operator() {
            if precedence < min_precedence {
                break;
            }
            self.cursor += 1;
            let rhs = self.parse_precedence(precedence + 1)?;
            lhs = match operator {
                InfixOperator::Binary(operator) => {
                    let (lhs, rhs) = if operator.requires_integer_operands() {
                        (lhs.into_expression()?, rhs.into_expression()?)
                    } else {
                        (lhs.into_value()?, rhs.into_value()?)
                    };
                    ParsedExpression::Value(SimpleExpr::Binary {
                        lhs: Box::new(lhs),
                        op: operator,
                        rhs: Box::new(rhs),
                    })
                }
                InfixOperator::Compare(op) => {
                    let lhs = lhs.into_expression()?;
                    let rhs = rhs.into_expression()?;
                    ParsedExpression::Condition(SimpleCondition::Comparison { lhs, op, rhs })
                }
                InfixOperator::And => ParsedExpression::Condition(SimpleCondition::And(
                    Box::new(lhs.into_condition()),
                    Box::new(rhs.into_condition()),
                )),
                InfixOperator::Or => ParsedExpression::Condition(SimpleCondition::Or(
                    Box::new(lhs.into_condition()),
                    Box::new(rhs.into_condition()),
                )),
            };
        }
        Ok(lhs)
    }

    fn parse_primary(&mut self) -> Result<ParsedExpression, String> {
        let token = self
            .tokens
            .get(self.cursor)
            .ok_or_else(|| "unexpected end of expression".to_string())?
            .clone();
        self.cursor += 1;
        match token {
            ExprToken::Int(value) => Ok(ParsedExpression::Value(SimpleExpr::Int(value))),
            ExprToken::Float(value) => Ok(ParsedExpression::Value(SimpleExpr::Float(value))),
            ExprToken::StringLiteral(value) => {
                Ok(ParsedExpression::Value(SimpleExpr::StringLiteral(value)))
            }
            ExprToken::Identifier { name, source_span } => {
                if name == "true" {
                    return Ok(ParsedExpression::Value(SimpleExpr::Bool(true)));
                }
                if name == "false" {
                    return Ok(ParsedExpression::Value(SimpleExpr::Bool(false)));
                }
                self.consume_explicit_generic_arguments()?;
                if matches!(self.tokens.get(self.cursor), Some(ExprToken::LParen)) {
                    self.cursor += 1;
                    let mut args = Vec::new();
                    if !matches!(self.tokens.get(self.cursor), Some(ExprToken::RParen)) {
                        loop {
                            args.push(self.parse_precedence(0)?.into_expression()?);
                            if matches!(self.tokens.get(self.cursor), Some(ExprToken::Comma)) {
                                self.cursor += 1;
                                continue;
                            }
                            break;
                        }
                    }
                    match self.tokens.get(self.cursor) {
                        Some(ExprToken::RParen) => {
                            self.cursor += 1;
                            Ok(ParsedExpression::Value(SimpleExpr::Call {
                                target: name,
                                args,
                                source_span: Some(source_span),
                                resolved_target: None,
                            }))
                        }
                        _ => Err("expected ')' after call arguments".to_string()),
                    }
                } else {
                    self.parse_identifier_access_chain(name)
                        .map(ParsedExpression::Value)
                }
            }
            ExprToken::Operator(ExprBinaryOp::Subtract) => {
                let operand = self.parse_precedence(110)?.into_value()?;
                Ok(ParsedExpression::Value(SimpleExpr::Unary {
                    op: ExprUnaryOp::Negate,
                    operand: Box::new(operand),
                }))
            }
            ExprToken::Operator(ExprBinaryOp::Add) => self.parse_precedence(110),
            ExprToken::BitwiseNot => {
                let operand = self.parse_precedence(110)?.into_value()?;
                Ok(ParsedExpression::Value(SimpleExpr::Unary {
                    op: ExprUnaryOp::BitwiseNot,
                    operand: Box::new(operand),
                }))
            }
            ExprToken::LogicalNot => Ok(ParsedExpression::Condition(SimpleCondition::Not(
                Box::new(self.parse_precedence(110)?.into_condition()),
            ))),
            ExprToken::LParen => {
                let expr = self.parse_precedence(0)?;
                match self.tokens.get(self.cursor) {
                    Some(ExprToken::RParen) => {
                        self.cursor += 1;
                        Ok(expr)
                    }
                    _ => Err("expected ')' in expression".to_string()),
                }
            }
            other => Err(format!("unexpected token {other:?} in expression")),
        }
    }

    fn parse_identifier_access_chain(&mut self, first: String) -> Result<SimpleExpr, String> {
        let mut collection_path = first;
        let mut index_expr: Option<SimpleExpr> = None;
        let mut nested_index: Option<SimpleExpr> = None;
        let mut suffix = String::new();
        loop {
            if matches!(self.tokens.get(self.cursor), Some(ExprToken::Dot)) {
                if nested_index.is_some() {
                    return Err(
                        "field access after a second collection index is unsupported in expression path"
                            .to_string(),
                    );
                }
                if let Some(ExprToken::Identifier {
                    name: method,
                    source_span,
                }) = self.tokens.get(self.cursor + 1).cloned()
                {
                    let after_method = self.cursor + 2;
                    let call_open =
                        if matches!(self.tokens.get(after_method), Some(ExprToken::ColonColon)) {
                            self.generic_arguments_end(after_method)?
                        } else {
                            after_method
                        };
                    if !matches!(self.tokens.get(call_open), Some(ExprToken::LParen)) {
                        // This is a normal path segment, not a method call.
                        self.cursor += 1;
                        self.cursor = after_method;
                        if index_expr.is_none() {
                            collection_path.push('.');
                            collection_path.push_str(&method);
                        } else {
                            if !suffix.is_empty() {
                                suffix.push('.');
                            }
                            suffix.push_str(&method);
                        }
                        continue;
                    }
                    self.cursor = after_method;
                    self.consume_explicit_generic_arguments()?;
                    self.cursor += 1;
                    let receiver = if let Some(index) = index_expr {
                        SimpleExpr::IndexedPath {
                            collection_path,
                            index: Box::new(index),
                            suffix,
                            nested_index: nested_index.map(Box::new),
                        }
                    } else {
                        SimpleExpr::Identifier(collection_path)
                    };
                    let mut args = vec![receiver];
                    if !matches!(self.tokens.get(self.cursor), Some(ExprToken::RParen)) {
                        loop {
                            args.push(self.parse_precedence(0)?.into_expression()?);
                            if matches!(self.tokens.get(self.cursor), Some(ExprToken::Comma)) {
                                self.cursor += 1;
                                continue;
                            }
                            break;
                        }
                    }
                    return match self.tokens.get(self.cursor) {
                        Some(ExprToken::RParen) => {
                            self.cursor += 1;
                            Ok(SimpleExpr::Call {
                                target: method,
                                args,
                                source_span: Some(source_span),
                                resolved_target: None,
                            })
                        }
                        _ => Err("expected ')' after receiver call arguments".to_string()),
                    };
                }
                self.cursor += 1;
                let Some(ExprToken::Identifier { name: segment, .. }) =
                    self.tokens.get(self.cursor).cloned()
                else {
                    return Err("expected identifier after '.' in expression path".to_string());
                };
                self.cursor += 1;
                if index_expr.is_none() {
                    collection_path.push('.');
                    collection_path.push_str(&segment);
                } else {
                    if !suffix.is_empty() {
                        suffix.push('.');
                    }
                    suffix.push_str(&segment);
                }
                continue;
            }
            if matches!(self.tokens.get(self.cursor), Some(ExprToken::LBracket)) {
                self.cursor += 1;
                let expression = self.parse_precedence(0)?.into_value()?;
                if let Some(const_i64) = eval_const_i64(&expression) {
                    if const_i64 < 0 {
                        return Err(
                            "negative collection indices are unsupported (use .length/.max_length)"
                                .to_string(),
                        );
                    }
                }
                match self.tokens.get(self.cursor) {
                    Some(ExprToken::RBracket) => {
                        self.cursor += 1;
                        if index_expr.is_none() {
                            index_expr = Some(expression);
                        } else if nested_index.is_none() && !suffix.is_empty() {
                            nested_index = Some(expression);
                        } else {
                            return Err(
                                "second collection index requires one field path in expression path"
                                    .to_string(),
                            );
                        }
                    }
                    _ => return Err("expected ']' in expression path".to_string()),
                }
                continue;
            }
            break;
        }
        if let Some(index) = index_expr {
            Ok(SimpleExpr::IndexedPath {
                collection_path,
                index: Box::new(index),
                suffix,
                nested_index: nested_index.map(Box::new),
            })
        } else {
            Ok(SimpleExpr::Identifier(collection_path))
        }
    }

    fn consume_explicit_generic_arguments(&mut self) -> Result<(), String> {
        if !matches!(self.tokens.get(self.cursor), Some(ExprToken::ColonColon)) {
            return Ok(());
        }
        let _ = self.generic_arguments_end(self.cursor)?;
        Err(
            "explicit generic function calls are not supported; remove the explicit arguments and infer from the first parameter's generic struct"
                .to_string(),
        )
    }

    fn generic_arguments_end(&self, start: usize) -> Result<usize, String> {
        if !matches!(self.tokens.get(start), Some(ExprToken::ColonColon))
            || !matches!(self.tokens.get(start + 1), Some(ExprToken::Less))
        {
            return Err("expected '<' after '::' in explicit generic call".to_string());
        }
        let mut depth = 1usize;
        let mut cursor = start + 2;
        let mut has_argument = false;
        while let Some(token) = self.tokens.get(cursor) {
            match token {
                ExprToken::Less => depth += 1,
                ExprToken::Greater => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        if !has_argument {
                            return Err(
                                "explicit generic call requires at least one argument".to_string()
                            );
                        }
                        return Ok(cursor + 1);
                    }
                }
                ExprToken::Operator(ExprBinaryOp::ShiftRight) if depth >= 2 => {
                    depth -= 2;
                    if depth == 0 {
                        if !has_argument {
                            return Err(
                                "explicit generic call requires at least one argument".to_string()
                            );
                        }
                        return Ok(cursor + 1);
                    }
                }
                ExprToken::Comma if depth == 1 => {}
                ExprToken::ColonColon => {
                    return Err("nested explicit generic call is not a type argument".to_string());
                }
                _ if depth == 1 => has_argument = true,
                _ => {}
            }
            cursor += 1;
        }
        Err("missing closing '>' in explicit generic call".to_string())
    }

    fn peek_infix_operator(&self) -> Option<(InfixOperator, u8)> {
        let operator = match self.tokens.get(self.cursor)? {
            ExprToken::Operator(operator) => InfixOperator::Binary(*operator),
            ExprToken::Compare(operator) => InfixOperator::Compare(*operator),
            ExprToken::Less => InfixOperator::Compare(ComparisonOp::Lt),
            ExprToken::Greater => InfixOperator::Compare(ComparisonOp::Gt),
            ExprToken::LogicalAnd => InfixOperator::And,
            ExprToken::LogicalOr => InfixOperator::Or,
            _ => return None,
        };
        Some((operator, operator.precedence()))
    }
}

#[cfg(test)]
mod expression_parser_tests {
    use super::*;

    #[test]
    fn conversion_statement_retains_body_relative_method_span() {
        let statement = "  output.from_i32(42)";
        let parsed =
            parse_from_conversion_statement_at(statement, 20).expect("conversion statement parses");
        let SimpleStmt::Convert { method_span, .. } = parsed else {
            panic!("expected conversion statement");
        };
        let source = "  output.from_i32(42)";
        assert_eq!(
            &source[method_span.start as usize - 20..method_span.end as usize - 20],
            "from_i32"
        );
    }

    #[test]
    fn test_only_parser_entrypoints_accept_their_supported_forms() {
        let mut types = TypeTable::new();
        assert!(parse_let_statement("let value: i32 = 42", &mut types).is_ok());
        assert!(parse_assignment_statement("value = 42").is_ok());
        assert!(parse_assignment_target("value.field", 0).is_ok());
        assert!(parse_from_conversion_statement("output.from_i32(42)").is_ok());
        assert!(parse_call_statement("dispatch()").is_ok());
        assert!(parse_return_statement("return 42").is_ok());
        assert!(parse_for_control_segment("i = 0", &mut types).is_ok());
        assert_eq!(
            split_for_header("i = 0; i < 1; i += 1")
                .expect("three for-header segments")
                .len(),
            3
        );
    }

    #[test]
    fn parses_c_integer_operator_precedence() {
        let bitwise = parse_simple_expression("1 | 2 ^ 3 & 4").expect("bitwise expression");
        let SimpleExpr::Binary {
            op: ExprBinaryOp::BitOr,
            lhs,
            rhs,
        } = bitwise
        else {
            panic!("bitwise-or binds loosest: {bitwise:?}");
        };
        assert!(matches!(*lhs, SimpleExpr::Int(1)));
        let SimpleExpr::Binary {
            op: ExprBinaryOp::BitXor,
            lhs,
            rhs,
        } = *rhs
        else {
            panic!("xor binds inside or");
        };
        assert!(matches!(*lhs, SimpleExpr::Int(2)));
        let SimpleExpr::Binary {
            op: ExprBinaryOp::BitAnd,
            lhs,
            rhs,
        } = *rhs
        else {
            panic!("and binds inside xor");
        };
        assert!(matches!(*lhs, SimpleExpr::Int(3)));
        assert!(matches!(*rhs, SimpleExpr::Int(4)));

        let shifted = parse_simple_expression("1 + 2 << 1").expect("addition before shift");
        let SimpleExpr::Binary {
            op: ExprBinaryOp::ShiftLeft,
            lhs,
            rhs,
        } = shifted
        else {
            panic!("shift binds looser than addition");
        };
        assert!(matches!(*rhs, SimpleExpr::Int(1)));
        assert!(matches!(
            *lhs,
            SimpleExpr::Binary {
                op: ExprBinaryOp::Add,
                ..
            }
        ));

        let shifted = parse_simple_expression("8 >> 1 + 1").expect("addition in shift count");
        assert!(matches!(
            shifted,
            SimpleExpr::Binary {
                op: ExprBinaryOp::ShiftRight,
                lhs,
                rhs,
            } if matches!(*lhs, SimpleExpr::Int(8))
                && matches!(*rhs, SimpleExpr::Binary { op: ExprBinaryOp::Add, .. })
        ));
    }

    #[test]
    fn preserves_unary_negation_in_expression_ast() {
        let negative_zero = parse_value_expression("-0.0").expect("negative zero literal");
        assert!(matches!(
            negative_zero,
            SimpleExpr::Unary {
                op: ExprUnaryOp::Negate,
                operand,
            } if matches!(*operand, SimpleExpr::Float(value) if value.to_bits() == 0.0_f64.to_bits())
        ));

        let negative_constant =
            parse_value_expression("-ZERO_F32").expect("negated typed constant");
        assert!(matches!(
            negative_constant,
            SimpleExpr::Unary {
                op: ExprUnaryOp::Negate,
                operand,
            } if matches!(operand.as_ref(), SimpleExpr::Identifier(name) if name == "ZERO_F32")
        ));

        let subtraction = parse_value_expression("0.0 - ZERO_F32").expect("binary subtraction");
        assert!(matches!(
            subtraction,
            SimpleExpr::Binary {
                lhs,
                op: ExprBinaryOp::Subtract,
                rhs,
            } if matches!(*lhs, SimpleExpr::Float(0.0))
                && matches!(rhs.as_ref(), SimpleExpr::Identifier(name) if name == "ZERO_F32")
        ));
    }

    #[test]
    fn comparison_binding_and_parentheses_follow_c_precedence() {
        let unparenthesized = parse_value_expression("a & b == c").expect("mixed expression");
        assert!(matches!(
            unparenthesized,
            SimpleExpr::Binary {
                op: ExprBinaryOp::BitAnd,
                lhs,
                rhs,
            } if matches!(lhs.as_ref(), SimpleExpr::Identifier(name) if name == "a")
                && matches!(rhs.as_ref(), SimpleExpr::Condition(condition)
                    if matches!(condition.as_ref(), SimpleCondition::Comparison {
                        lhs: SimpleExpr::Identifier(name),
                        op: ComparisonOp::Eq,
                        rhs: SimpleExpr::Identifier(other),
                    } if name == "b" && other == "c"))
        ));

        let parenthesized = parse_simple_condition("(a & b) == c").expect("flags comparison");
        assert!(matches!(
            parenthesized,
            SimpleCondition::Comparison {
                lhs: SimpleExpr::Binary { op: ExprBinaryOp::BitAnd, .. },
                op: ComparisonOp::Eq,
                rhs: SimpleExpr::Identifier(ref name),
            } if name == "c"
        ));
    }

    #[test]
    fn condition_and_value_contexts_share_tokens_and_keep_short_circuit_tree() {
        let condition = parse_simple_condition("a && b || c").expect("logical condition");
        assert!(matches!(
            condition,
            SimpleCondition::Or(lhs, rhs)
                if matches!(*lhs, SimpleCondition::And(_, _))
                    && matches!(*rhs, SimpleCondition::Expr(SimpleExpr::Identifier(ref name)) if name == "c")
        ));

        let call = parse_simple_expression("check(a == b)").expect("boolean call argument");
        assert!(matches!(
            call,
            SimpleExpr::Call { args, .. }
                if matches!(args.as_slice(), [SimpleExpr::Condition(condition)]
                    if matches!(condition.as_ref(), SimpleCondition::Comparison { op: ComparisonOp::Eq, .. }))
        ));

        let complement = parse_simple_expression("~flags").expect("bitwise complement");
        assert!(matches!(
            complement,
            SimpleExpr::Unary {
                op: ExprUnaryOp::BitwiseNot,
                operand,
            } if matches!(*operand, SimpleExpr::Identifier(ref name) if name == "flags")
        ));
    }

    #[test]
    fn shift_tokens_do_not_break_nested_generic_angle_diagnostics() {
        let error = parse_simple_expression("check::<Outer<Inner>>")
            .expect_err("explicit generics remain unsupported");
        assert!(
            error.contains("explicit generic function calls are not supported"),
            "{error}"
        );
        assert!(parse_simple_expression("1 << 2").is_ok());
        assert!(parse_simple_expression("4 >> 1").is_ok());
    }
}
