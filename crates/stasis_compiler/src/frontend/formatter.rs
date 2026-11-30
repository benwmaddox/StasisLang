use std::ops::Range;

use super::parser::generic_angle_ranges;

const INDENT_WIDTH: usize = 4;
pub const LINE_WIDTH: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Word,
    Number,
    String,
    Backtick,
    LineComment,
    BlockComment,
    Symbol,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Token {
    kind: TokenKind,
    text: String,
    start: usize,
    end: usize,
    newline_before: bool,
    blank_before: bool,
}

impl Token {
    fn is_symbol(&self, expected: &str) -> bool {
        self.kind == TokenKind::Symbol && self.text == expected
    }

    fn is_word(&self, expected: &str) -> bool {
        self.kind == TokenKind::Word && self.text == expected
    }

    fn is_comment(&self) -> bool {
        matches!(self.kind, TokenKind::LineComment | TokenKind::BlockComment)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BraceKind {
    Block,
    Enum,
    Function,
    /// `Name { field: value, ... }` inside a body, kept on one line.
    StructLiteral,
}

#[derive(Debug, Clone, Copy)]
struct ParenContext {
    wrapped: bool,
    for_header: bool,
}

#[derive(Debug, Default)]
struct Writer {
    output: String,
    line: String,
    indent: usize,
    extra_indent_once: usize,
}

impl Writer {
    fn column(&self) -> usize {
        if self.line.is_empty() {
            (self.indent + self.extra_indent_once) * INDENT_WIDTH
        } else {
            self.line.chars().count()
        }
    }

    fn line_is_empty(&self) -> bool {
        self.line.is_empty()
    }

    fn ensure_indent(&mut self) {
        if self.line.is_empty() {
            let count = (self.indent + self.extra_indent_once) * INDENT_WIDTH;
            self.line.push_str(&" ".repeat(count));
            self.extra_indent_once = 0;
        }
    }

    fn write(&mut self, text: &str) {
        self.ensure_indent();
        self.line.push_str(text);
    }

    fn space(&mut self) {
        if !self.line.is_empty() && !self.line.ends_with(' ') {
            self.line.push(' ');
        }
    }

    fn trim_line_end(&mut self) {
        let trimmed = self.line.trim_end_matches([' ', '\t']).len();
        self.line.truncate(trimmed);
    }

    fn newline(&mut self) {
        self.trim_line_end();
        if !self.line.is_empty() {
            self.output.push_str(&self.line);
        }
        self.output.push('\n');
        self.line.clear();
        self.extra_indent_once = 0;
    }

    fn blank_line(&mut self) {
        if !self.line.is_empty() {
            self.newline();
        }
        while self.output.ends_with("\n\n\n") {
            self.output.pop();
        }
        if !self.output.is_empty() && !self.output.ends_with("\n\n") {
            self.output.push('\n');
        }
    }

    fn newline_if_needed(&mut self) {
        if !self.line.is_empty() {
            self.newline();
        }
    }

    fn write_multiline_comment(&mut self, text: &str) {
        let mut lines = text.split('\n');
        if let Some(first) = lines.next() {
            self.write(first.trim_end_matches('\r'));
        }
        for line in lines {
            self.newline();
            self.line.push_str(line.trim_end_matches('\r'));
        }
    }

    fn finish(mut self) -> String {
        self.newline_if_needed();
        self.output
            .truncate(self.output.trim_end_matches('\n').len());
        self.output.push('\n');
        self.output
    }
}

pub fn format_source(source: &str) -> Result<String, String> {
    let generic_angles = generic_angle_ranges(source)?;
    let scanned = canonicalize_enum_commas(&scan(source)?)?;
    let tokens = split_generic_shift_closers(&scanned, &generic_angles);
    let formatted = apply_source_line_endings(&render(&tokens, &generic_angles)?, source);
    let formatted_angles = generic_angle_ranges(&formatted)?;
    let scanned_formatted = scan(&formatted)?;
    let formatted_tokens = split_generic_shift_closers(&scanned_formatted, &formatted_angles);
    let original_significant = significant_tokens(&tokens);
    let formatted_significant = significant_tokens(&formatted_tokens);
    if original_significant != formatted_significant {
        return Err("formatter changed the Stasis token stream".to_string());
    }
    if compiler_tokens_without_enum_commas(source)?
        != compiler_tokens_without_enum_commas(&formatted)?
    {
        return Err("formatter changed the compiler token stream".to_string());
    }
    Ok(formatted)
}

fn split_generic_shift_closers(tokens: &[Token], generic_angles: &[Range<usize>]) -> Vec<Token> {
    let mut split = Vec::with_capacity(tokens.len());
    for token in tokens {
        let middle = token.start + 1;
        let is_nested_generic_close = token.is_symbol(">>")
            && generic_angles
                .iter()
                .any(|range| range.start == token.start && range.end == middle)
            && generic_angles
                .iter()
                .any(|range| range.start == middle && range.end == token.end);
        if is_nested_generic_close {
            let mut first = token.clone();
            first.text = ">".to_string();
            first.end = middle;
            let mut second = token.clone();
            second.text = ">".to_string();
            second.start = middle;
            second.newline_before = false;
            second.blank_before = false;
            split.push(first);
            split.push(second);
        } else {
            split.push(token.clone());
        }
    }
    split
}

fn apply_source_line_endings(formatted: &str, source: &str) -> String {
    let bytes = source.as_bytes();
    let mut line_endings = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            line_endings.push("\r\n");
            index += 2;
        } else if bytes[index] == b'\r' {
            line_endings.push("\r");
            index += 1;
        } else if bytes[index] == b'\n' {
            line_endings.push("\n");
            index += 1;
        } else {
            index += 1;
        }
    }

    let fallback = line_endings.last().copied().unwrap_or("\n");
    let mut output = String::with_capacity(formatted.len());
    let mut line = 0usize;
    for character in formatted.chars() {
        if character == '\n' {
            output.push_str(line_endings.get(line).copied().unwrap_or(fallback));
            line += 1;
        } else {
            output.push(character);
        }
    }
    output
}

fn normalize_line_endings(source: &str) -> String {
    source.replace("\r\n", "\n").replace('\r', "\n")
}

fn compiler_tokens_without_enum_commas(
    source: &str,
) -> Result<Vec<(super::lexer::TokenKind, &str)>, String> {
    use super::lexer::TokenKind as CompilerTokenKind;

    let tokens = super::lexer::lex(source)?;
    let mut normalized = Vec::new();
    let mut brace_depth = 0usize;
    let mut pending_enum = false;
    let mut enum_depth = None;
    for token in tokens {
        let text = &source[token.start..token.end];
        if brace_depth == 0 && token.kind == CompilerTokenKind::Identifier && text == "enum" {
            pending_enum = true;
        }
        if token.kind == CompilerTokenKind::LBrace {
            brace_depth += 1;
            if pending_enum {
                enum_depth = Some(brace_depth);
                pending_enum = false;
            }
        }
        let enum_comma = token.kind == CompilerTokenKind::Comma
            && enum_depth.is_some_and(|depth| depth == brace_depth);
        if !enum_comma {
            normalized.push((token.kind, text));
        }
        if token.kind == CompilerTokenKind::RBrace {
            if enum_depth == Some(brace_depth) {
                enum_depth = None;
            }
            brace_depth = brace_depth.saturating_sub(1);
        }
    }
    Ok(normalized)
}

fn significant_tokens(tokens: &[Token]) -> Vec<(TokenKind, String)> {
    tokens
        .iter()
        .map(|token| (token.kind, normalize_line_endings(&token.text)))
        .collect()
}

fn canonicalize_enum_commas(tokens: &[Token]) -> Result<Vec<Token>, String> {
    let mut insert_after = vec![false; tokens.len()];
    let mut remove = vec![false; tokens.len()];
    let mut brace_depth = 0usize;
    let mut index = 0usize;

    while index < tokens.len() {
        let token = &tokens[index];
        if brace_depth == 0 && token.is_word("enum") {
            let name = next_non_comment_index(tokens, index + 1)
                .ok_or_else(|| "incomplete enum declaration".to_string())?;
            if tokens[name].kind != TokenKind::Word {
                return Err("expected enum name".to_string());
            }
            let open = next_non_comment_index(tokens, name + 1)
                .ok_or_else(|| "enum declaration is missing its body".to_string())?;
            if !tokens[open].is_symbol("{") {
                return Err("enum declaration is missing its opening brace".to_string());
            }

            let mut cursor = next_non_comment_index(tokens, open + 1)
                .ok_or_else(|| "enum declaration is missing its closing brace".to_string())?;
            while !tokens[cursor].is_symbol("}") {
                if tokens[cursor].kind != TokenKind::Word {
                    return Err("expected enum variant name".to_string());
                }
                let mut last_core = cursor;
                let mut delimiter = next_non_comment_index(tokens, cursor + 1)
                    .ok_or_else(|| "enum declaration is missing its closing brace".to_string())?;
                if tokens[delimiter].is_symbol("=") {
                    delimiter = next_non_comment_index(tokens, delimiter + 1)
                        .ok_or_else(|| "enum variant is missing its value".to_string())?;
                    if tokens[delimiter].is_symbol("-") {
                        delimiter = next_non_comment_index(tokens, delimiter + 1)
                            .ok_or_else(|| "enum variant is missing its value".to_string())?;
                    }
                    if tokens[delimiter].kind != TokenKind::Number {
                        return Err("enum variant value must be an integer".to_string());
                    }
                    last_core = delimiter;
                    delimiter = next_non_comment_index(tokens, delimiter + 1).ok_or_else(|| {
                        "enum declaration is missing its closing brace".to_string()
                    })?;
                }

                if tokens[delimiter].is_symbol(",") {
                    if delimiter != last_core + 1 {
                        remove[delimiter] = true;
                        insert_after[last_core] = true;
                    }
                    cursor = next_non_comment_index(tokens, delimiter + 1).ok_or_else(|| {
                        "enum declaration is missing its closing brace".to_string()
                    })?;
                } else if tokens[delimiter].kind == TokenKind::Word
                    || tokens[delimiter].is_symbol("}")
                {
                    insert_after[last_core] = true;
                    cursor = delimiter;
                } else {
                    return Err(format!(
                        "unexpected token '{}' after enum variant",
                        tokens[delimiter].text
                    ));
                }
            }
            index = cursor + 1;
            continue;
        }

        if token.is_symbol("{") {
            brace_depth += 1;
        } else if token.is_symbol("}") {
            brace_depth = brace_depth.saturating_sub(1);
        }
        index += 1;
    }

    let mut canonical =
        Vec::with_capacity(tokens.len() + insert_after.iter().filter(|add| **add).count());
    for (index, token) in tokens.iter().enumerate() {
        if !remove[index] {
            canonical.push(token.clone());
        }
        if insert_after[index] {
            canonical.push(Token {
                kind: TokenKind::Symbol,
                text: ",".to_string(),
                start: 0,
                end: 0,
                newline_before: false,
                blank_before: false,
            });
        }
    }
    Ok(canonical)
}

fn next_non_comment_index(tokens: &[Token], start: usize) -> Option<usize> {
    tokens
        .iter()
        .enumerate()
        .skip(start)
        .find(|(_, token)| !token.is_comment())
        .map(|(index, _)| index)
}

fn scan(source: &str) -> Result<Vec<Token>, String> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut cursor = 0usize;
    let mut newline_count = 0usize;

    while cursor < bytes.len() {
        if bytes[cursor].is_ascii_whitespace() {
            if bytes[cursor] == b'\n' {
                newline_count += 1;
                cursor += 1;
            } else if bytes[cursor] == b'\r' {
                newline_count += 1;
                cursor += 1;
                if cursor < bytes.len() && bytes[cursor] == b'\n' {
                    cursor += 1;
                }
            } else {
                cursor += 1;
            }
            continue;
        }

        let start = cursor;
        let kind;
        if bytes[cursor] == b'/' && cursor + 1 < bytes.len() && bytes[cursor + 1] == b'/' {
            cursor += 2;
            while cursor < bytes.len() && !matches!(bytes[cursor], b'\r' | b'\n') {
                cursor += 1;
            }
            kind = TokenKind::LineComment;
        } else if bytes[cursor] == b'/' && cursor + 1 < bytes.len() && bytes[cursor + 1] == b'*' {
            cursor += 2;
            let mut closed = false;
            while cursor + 1 < bytes.len() {
                if bytes[cursor] == b'*' && bytes[cursor + 1] == b'/' {
                    cursor += 2;
                    closed = true;
                    break;
                }
                cursor += utf8_width(bytes[cursor]);
            }
            if !closed {
                return Err("unterminated block comment".to_string());
            }
            kind = TokenKind::BlockComment;
        } else if bytes[cursor] == b'"' {
            cursor += 1;
            let mut closed = false;
            while cursor < bytes.len() {
                if bytes[cursor] == b'\\' {
                    cursor += 1;
                    if cursor < bytes.len() {
                        cursor += utf8_width(bytes[cursor]);
                    }
                    continue;
                }
                if bytes[cursor] == b'"' {
                    cursor += 1;
                    closed = true;
                    break;
                }
                cursor += utf8_width(bytes[cursor]);
            }
            if !closed {
                return Err("unterminated string literal".to_string());
            }
            kind = TokenKind::String;
        } else if bytes[cursor] == b'`' {
            cursor += 1;
            let mut closed = false;
            while cursor < bytes.len() {
                if bytes[cursor] == b'`' {
                    cursor += 1;
                    closed = true;
                    break;
                }
                cursor += utf8_width(bytes[cursor]);
            }
            if !closed {
                return Err("unterminated backtick literal".to_string());
            }
            kind = TokenKind::Backtick;
        } else if is_word_start(bytes[cursor]) {
            cursor += 1;
            while cursor < bytes.len() && is_word_continue(bytes[cursor]) {
                cursor += 1;
            }
            kind = TokenKind::Word;
        } else if bytes[cursor].is_ascii_digit() {
            cursor += 1;
            while cursor < bytes.len() {
                if bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_' {
                    cursor += 1;
                } else if bytes[cursor] == b'.'
                    && cursor + 1 < bytes.len()
                    && bytes[cursor + 1].is_ascii_digit()
                {
                    cursor += 1;
                } else if matches!(bytes[cursor], b'+' | b'-')
                    && matches!(bytes[cursor - 1], b'e' | b'E')
                    && cursor + 1 < bytes.len()
                    && bytes[cursor + 1].is_ascii_digit()
                {
                    cursor += 1;
                } else {
                    break;
                }
            }
            kind = TokenKind::Number;
        } else {
            let width = matched_operator_width(&bytes[cursor..]);
            cursor += width;
            kind = TokenKind::Symbol;
        }

        let text = source
            .get(start..cursor)
            .ok_or_else(|| "formatter encountered an invalid UTF-8 boundary".to_string())?
            .to_string();
        tokens.push(Token {
            kind,
            text,
            start,
            end: cursor,
            newline_before: newline_count > 0,
            blank_before: newline_count > 1,
        });
        newline_count = 0;
    }

    Ok(tokens)
}

fn utf8_width(byte: u8) -> usize {
    if byte < 0x80 {
        1
    } else if byte < 0xE0 {
        2
    } else if byte < 0xF0 {
        3
    } else {
        4
    }
}

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_word_continue(byte: u8) -> bool {
    is_word_start(byte) || byte.is_ascii_digit()
}

fn matched_operator_width(bytes: &[u8]) -> usize {
    if bytes.len() >= 2 {
        let pair = &bytes[..2];
        if matches!(
            pair,
            b"+="
                | b"-="
                | b"*="
                | b"/="
                | b"%="
                | b"=="
                | b"!="
                | b"<="
                | b">="
                | b"<<"
                | b">>"
                | b"&&"
                | b"||"
                | b"->"
                | b"::"
        ) {
            return 2;
        }
    }
    utf8_width(bytes[0])
}

fn render(tokens: &[Token], generic_angles: &[Range<usize>]) -> Result<String, String> {
    let mut writer = Writer::default();
    let mut braces = Vec::<BraceKind>::new();
    let mut brace_content = Vec::<bool>::new();
    let mut parens = Vec::<ParenContext>::new();
    let mut bracket_depth = 0usize;
    let mut last_significant: Option<&Token> = None;
    let mut last_was_unary = false;
    let mut force_space_after_comment = false;
    let mut enum_member_started = false;
    let mut top_level_kind: Option<String> = None;
    let mut top_level_has_enum = false;
    let mut top_level_has_function_body = false;

    let mut index = 0usize;
    while index < tokens.len() {
        let token = &tokens[index];

        let inside_function = braces.contains(&BraceKind::Function);
        let between_function_items = inside_function && brace_content.last() == Some(&true);
        let top_level_comment_boundary = braces.is_empty()
            && token.blank_before
            && (token.is_comment()
                || index
                    .checked_sub(1)
                    .and_then(|previous| tokens.get(previous))
                    .is_some_and(Token::is_comment));
        if !token.is_symbol("}") {
            if let Some(content) = brace_content.last_mut() {
                *content = true;
            }
        }
        if top_level_comment_boundary {
            writer.blank_line();
        } else if between_function_items
            && token.blank_before
            && !writer.line_is_empty()
            && token.is_comment()
        {
            writer.blank_line();
        } else if between_function_items
            && token.blank_before
            && !token.is_symbol("}")
            && writer.line_is_empty()
            && !writer.output.ends_with("\n\n")
            && !writer.output.is_empty()
        {
            writer.blank_line();
        }

        if token.kind == TokenKind::LineComment {
            let attached = !token.newline_before && !writer.line_is_empty();
            if !writer.line_is_empty() {
                writer.space();
            }
            writer.write(&token.text);
            writer.newline();
            if attached
                && braces.is_empty()
                && last_significant
                    .is_some_and(|previous| previous.is_symbol(";") || previous.is_symbol("}"))
            {
                if !keeps_top_level_group(tokens, index + 1, top_level_kind.as_deref()) {
                    writer.blank_line();
                    top_level_kind = None;
                    top_level_has_enum = false;
                    top_level_has_function_body = false;
                }
            } else if last_significant.is_some_and(is_operator) {
                writer.extra_indent_once = 1;
            }
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.kind == TokenKind::BlockComment {
            let starts_line = writer.line_is_empty();
            let closes_line = last_significant.is_some_and(|previous| {
                (previous.is_symbol(";")
                    && !parens.last().is_some_and(|context| context.for_header))
                    || previous.is_symbol("{")
                    || previous.is_symbol("}")
            });
            if !writer.line_is_empty() {
                writer.space();
            }
            if token.text.contains(['\r', '\n']) {
                writer.write_multiline_comment(&token.text);
            } else {
                writer.write(&token.text);
            }
            if starts_line || closes_line || token.text.contains(['\r', '\n']) {
                writer.newline();
                if closes_line
                    && braces.is_empty()
                    && last_significant
                        .is_some_and(|previous| previous.is_symbol(";") || previous.is_symbol("}"))
                {
                    if !keeps_top_level_group(tokens, index + 1, top_level_kind.as_deref()) {
                        writer.blank_line();
                        top_level_kind = None;
                        top_level_has_enum = false;
                        top_level_has_function_body = false;
                    }
                }
            } else {
                force_space_after_comment = true;
            }
            index += 1;
            continue;
        }

        if braces.last() == Some(&BraceKind::Enum)
            && parens.is_empty()
            && bracket_depth == 0
            && token.kind == TokenKind::Word
            && enum_member_started
            && !last_significant.is_some_and(|previous| previous.is_symbol("="))
        {
            writer.newline_if_needed();
        }

        if braces.is_empty() && parens.is_empty() && bracket_depth == 0 && top_level_kind.is_none()
        {
            if token.kind == TokenKind::Word {
                top_level_kind = Some(token.text.clone());
            }
        }
        if braces.is_empty() && parens.is_empty() && bracket_depth == 0 && token.is_word("enum") {
            top_level_has_enum = true;
        }
        if braces.is_empty()
            && parens.is_empty()
            && bracket_depth == 0
            && (token.is_word("function") || token.is_word("test"))
        {
            top_level_has_function_body = true;
        }

        if token.is_symbol("{")
            && !braces.is_empty()
            && last_significant.is_some_and(|previous| {
                previous.kind == TokenKind::Word && !previous.is_word("else")
            })
        {
            writer.space();
            writer.write("{");
            if !next_significant(tokens, index + 1).is_some_and(|next| next.is_symbol("}")) {
                writer.space();
            }
            braces.push(BraceKind::StructLiteral);
            brace_content.push(false);
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.is_symbol("}") && braces.last() == Some(&BraceKind::StructLiteral) {
            braces.pop();
            brace_content.pop();
            if last_significant.is_some_and(|previous| !previous.is_symbol("{")) {
                writer.space();
            }
            writer.write("}");
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.is_symbol("{") {
            if !writer.line_is_empty() {
                writer.space();
            }
            writer.write("{");
            writer.indent += 1;
            let kind = if top_level_has_enum && braces.is_empty() {
                enum_member_started = false;
                BraceKind::Enum
            } else if braces.is_empty() && top_level_has_function_body {
                BraceKind::Function
            } else {
                BraceKind::Block
            };
            braces.push(kind);
            brace_content.push(false);
            if !has_attached_line_comment(tokens, index + 1) {
                writer.newline();
            }
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.is_symbol("}") {
            writer.newline_if_needed();
            writer.indent = writer.indent.saturating_sub(1);
            let closed = braces
                .pop()
                .ok_or_else(|| "unmatched closing brace".to_string())?;
            brace_content
                .pop()
                .ok_or_else(|| "unmatched closing brace content".to_string())?;
            if let Some(content) = brace_content.last_mut() {
                *content = true;
            }
            writer.write("}");
            if closed == BraceKind::Enum {
                enum_member_started = false;
            }
            let next = next_significant(tokens, index + 1);
            if !has_attached_comment(tokens, index + 1) {
                if next.is_some_and(|next| next.is_word("else")) {
                    writer.space();
                } else if !next.is_some_and(|next| next.is_symbol(";") || next.is_symbol(",")) {
                    if braces.is_empty() {
                        writer.blank_line();
                        top_level_kind = None;
                        top_level_has_enum = false;
                        top_level_has_function_body = false;
                    } else {
                        writer.newline();
                    }
                }
            }
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.is_symbol("(") {
            if needs_space_before(last_significant, token, false, last_was_unary)
                || force_space_after_comment
            {
                writer.space();
            }
            writer.write("(");
            let for_header = last_significant.is_some_and(|previous| previous.is_word("for"));
            let wrapped = !for_header && should_wrap_parens(tokens, index, writer.column());
            parens.push(ParenContext {
                wrapped,
                for_header,
            });
            if wrapped {
                writer.indent += 1;
                writer.newline();
            }
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.is_symbol(")") {
            let context = parens
                .pop()
                .ok_or_else(|| "unmatched closing parenthesis".to_string())?;
            if context.wrapped {
                writer.newline_if_needed();
                writer.indent = writer.indent.saturating_sub(1);
            }
            writer.write(")");
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.is_symbol("[") {
            writer.write("[");
            bracket_depth += 1;
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.is_symbol("]") {
            if bracket_depth == 0 {
                return Err("unmatched closing bracket".to_string());
            }
            bracket_depth -= 1;
            writer.write("]");
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.is_symbol(";") {
            writer.write(";");
            if parens.last().is_some_and(|context| context.for_header) {
                writer.space();
            } else if !has_attached_comment(tokens, index + 1) {
                writer.newline();
                if braces.is_empty() {
                    if !keeps_top_level_group(tokens, index + 1, top_level_kind.as_deref()) {
                        writer.blank_line();
                    }
                    top_level_kind = None;
                    top_level_has_enum = false;
                    top_level_has_function_body = false;
                }
            }
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if token.is_symbol(",") {
            writer.write(",");
            if braces.last() == Some(&BraceKind::Enum) && parens.is_empty() && bracket_depth == 0 {
                enum_member_started = false;
                if !tokens
                    .get(index + 1)
                    .is_some_and(|next| next.is_comment() && !next.newline_before)
                {
                    writer.newline();
                }
            } else if parens.last().is_some_and(|context| context.wrapped) {
                writer.newline();
            } else {
                writer.space();
            }
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if is_generic_angle_token(token, generic_angles) {
            writer.write(&token.text);
            last_significant = Some(token);
            last_was_unary = false;
            force_space_after_comment = false;
            index += 1;
            continue;
        }

        if matches!(token.text.as_str(), "&&" | "||")
            && parens.last().is_some_and(|context| context.wrapped)
            && !writer.line_is_empty()
        {
            writer.newline();
        }

        let unary = is_unary_operator(token, last_significant);
        let after_generic_open = last_significant.is_some_and(|previous| previous.is_symbol("<"))
            && last_significant
                .is_some_and(|previous| is_generic_angle_token(previous, generic_angles));
        if !after_generic_open
            && (needs_space_before(last_significant, token, unary, last_was_unary)
                || force_space_after_comment)
        {
            writer.space();
        }
        writer.write(&token.text);

        if braces.last() == Some(&BraceKind::Enum)
            && parens.is_empty()
            && bracket_depth == 0
            && token.kind == TokenKind::Word
        {
            enum_member_started = true;
        }

        last_significant = Some(token);
        last_was_unary = unary;
        force_space_after_comment = false;
        index += 1;
    }

    if !braces.is_empty() {
        return Err("unmatched opening brace".to_string());
    }
    if !parens.is_empty() {
        return Err("unmatched opening parenthesis".to_string());
    }
    if bracket_depth != 0 {
        return Err("unmatched opening bracket".to_string());
    }
    Ok(writer.finish())
}

fn is_generic_angle_token(token: &Token, generic_angles: &[Range<usize>]) -> bool {
    token.start != token.end
        && generic_angles
            .iter()
            .any(|range| range.start == token.start && range.end == token.end)
}

fn next_significant(tokens: &[Token], start: usize) -> Option<&Token> {
    tokens
        .get(start..)?
        .iter()
        .find(|token| !token.is_comment())
}

fn has_attached_comment(tokens: &[Token], index: usize) -> bool {
    tokens
        .get(index)
        .is_some_and(|token| token.is_comment() && !token.newline_before)
}

fn has_attached_line_comment(tokens: &[Token], index: usize) -> bool {
    tokens
        .get(index)
        .is_some_and(|token| token.kind == TokenKind::LineComment && !token.newline_before)
}

fn keeps_top_level_group(tokens: &[Token], start: usize, current_kind: Option<&str>) -> bool {
    let Some(current_kind) = current_kind else {
        return false;
    };
    let mut next = tokens
        .iter()
        .enumerate()
        .skip(start)
        .filter(|(_, token)| !token.is_comment());
    let Some((_, first)) = next.next() else {
        return false;
    };
    if first.kind != TokenKind::Word || first.text != current_kind {
        return false;
    }
    for (_, token) in next {
        if token.is_symbol("{") {
            return false;
        }
        if token.is_symbol(";") {
            return true;
        }
    }
    false
}

fn is_unary_operator(token: &Token, previous: Option<&Token>) -> bool {
    if token.kind != TokenKind::Symbol || !matches!(token.text.as_str(), "!" | "-" | "+" | "~") {
        return false;
    }
    previous.is_none_or(|previous| {
        previous.is_symbol("(")
            || previous.is_symbol("[")
            || previous.is_symbol("{")
            || previous.is_symbol(",")
            || previous.is_symbol(";")
            || previous.is_symbol(":")
            || is_operator(previous)
            || previous.is_word("return")
    })
}

fn is_operator(token: &Token) -> bool {
    token.kind == TokenKind::Symbol
        && matches!(
            token.text.as_str(),
            "=" | "+="
                | "-="
                | "*="
                | "/="
                | "%="
                | "=="
                | "!="
                | "<"
                | "<="
                | "<<"
                | ">"
                | ">="
                | ">>"
                | "+"
                | "-"
                | "*"
                | "/"
                | "%"
                | "&&"
                | "||"
                | "|"
                | "&"
                | "^"
                | "~"
                | "->"
        )
}

fn is_bitwise_or_shift_operator(token: &Token) -> bool {
    token.kind == TokenKind::Symbol && matches!(token.text.as_str(), "&" | "|" | "^" | "<<" | ">>")
}

fn needs_space_before(
    previous: Option<&Token>,
    current: &Token,
    current_is_unary: bool,
    previous_was_unary: bool,
) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    if current.is_symbol("(") {
        return previous.is_word("if")
            || previous.is_word("for")
            || previous.is_word("foreach")
            || (!previous_was_unary && is_bitwise_or_shift_operator(previous));
    }
    if matches!(current.text.as_str(), ")" | "]" | "," | ";" | ":" | ".") {
        return false;
    }
    if matches!(previous.text.as_str(), "(" | "[" | "." | "@") {
        return false;
    }
    if current.is_symbol("[") || current.is_symbol("@") {
        return current.is_symbol("@") && previous.kind == TokenKind::Word;
    }
    if current_is_unary {
        return previous.kind == TokenKind::Word
            || previous.kind == TokenKind::Number
            || previous.is_symbol(":")
            || is_operator(previous);
    }
    if previous_was_unary {
        return false;
    }
    if is_operator(current) || is_operator(previous) {
        return true;
    }
    if previous.is_symbol(":") || previous.is_symbol(",") {
        return true;
    }
    if previous.is_symbol("}") && current.is_word("else") {
        return true;
    }
    if previous.is_symbol(")") && current.kind == TokenKind::Word {
        return true;
    }
    matches!(
        (previous.kind, current.kind),
        (
            TokenKind::Word | TokenKind::Number | TokenKind::String | TokenKind::Backtick,
            TokenKind::Word | TokenKind::Number | TokenKind::String | TokenKind::Backtick
        )
    )
}

fn should_wrap_parens(tokens: &[Token], open_index: usize, current_column: usize) -> bool {
    let Some(close_index) = matching_close(tokens, open_index, "(", ")") else {
        return false;
    };
    if tokens[open_index + 1..close_index]
        .iter()
        .any(|token| token.kind == TokenKind::LineComment || token.text.contains(['\r', '\n']))
    {
        return true;
    }
    let estimated = tokens[open_index + 1..=close_index]
        .iter()
        .map(|token| token.text.chars().count() + 1)
        .sum::<usize>();
    current_column + estimated > LINE_WIDTH
}

fn matching_close(tokens: &[Token], open_index: usize, open: &str, close: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(open_index) {
        if token.is_symbol(open) {
            depth += 1;
        } else if token.is_symbol(close) {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{format_source, LINE_WIDTH};
    use crate::frontend::parser::generic_angle_ranges;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    #[test]
    fn formats_declarations_blocks_and_spacing() {
        let source = "struct Player{health :i32;position:Vec2;} enum Screen{Menu Playing} global state :Player; function damage (self:Player,amount:i32):void {if(amount<=0){return;}else{self.health-=amount;}}";
        let expected = "struct Player {\n    health: i32;\n    position: Vec2;\n}\n\nenum Screen {\n    Menu,\n    Playing,\n}\n\nglobal state: Player;\n\nfunction damage(self: Player, amount: i32): void {\n    if (amount <= 0) {\n        return;\n    } else {\n        self.health -= amount;\n    }\n}\n";
        assert_eq!(format_source(source).expect("format"), expected);
    }

    #[test]
    fn preserves_comments_strings_and_for_header_semicolons() {
        let source = "// header\nfunction main():i32{/* before */let value:i32=1/* plus */+2;for/* header */(let i:i32=0/* ; */;i<2;i+=1){value+=i;}print_string(\"{;}//\");return value;// tail\n}\n";
        let formatted = format_source(source).expect("format");
        assert!(formatted.contains("// header"));
        assert!(formatted.contains("/* before */"));
        assert!(formatted.contains("/* ; */"));
        assert!(formatted.contains("for /* header */ (let i: i32 = 0 /* ; */; i < 2; i += 1) {"));
        assert!(formatted.contains("print_string(\"{;}//\");"));
        assert!(formatted.contains("return value; // tail"));
        assert_eq!(format_source(&formatted).expect("reformat"), formatted);
    }

    #[test]
    fn wraps_long_parameter_lists_at_the_soft_limit() {
        let names = (0..18)
            .map(|index| format!("parameter_{index}: i32"))
            .collect::<Vec<_>>()
            .join(", ");
        let source = format!("function calculate({names}):i32{{return parameter_0;}}");
        let formatted = format_source(&source).expect("format");
        assert!(formatted.starts_with("function calculate(\n"));
        assert!(formatted.contains("    parameter_0: i32,\n"));
        assert!(formatted.contains("    parameter_17: i32\n): i32 {"));
        assert!(formatted
            .lines()
            .all(|line| line.chars().count() <= LINE_WIDTH));
        assert_eq!(format_source(&formatted).expect("reformat"), formatted);
    }

    #[test]
    fn preserves_crlf_while_normalizing_whitespace() {
        let source = "function main(): i32 {\r\n\treturn 0;   \r\n\r\n\r\n}\r\n\r\n";
        let expected = "function main(): i32 {\r\n    return 0;\r\n}\r\n";
        assert_eq!(format_source(source).expect("format"), expected);
    }

    #[test]
    fn accepts_any_line_endings_without_rewriting_them() {
        let lf = "function main(): i32 {\n    return 0;\n}\n";
        let crlf = "function main(): i32 {\r\n    return 0;\r\n}\r\n";
        let cr = "function main(): i32 {\r    return 0;\r}\r";
        let mixed = "function main(): i32 {\r\n    return 0;\n}\r";
        assert_eq!(format_source(lf).expect("format LF"), lf);
        assert_eq!(format_source(crlf).expect("format CRLF"), crlf);
        assert_eq!(format_source(cr).expect("format CR"), cr);
        assert_eq!(format_source(mixed).expect("format mixed"), mixed);
    }

    #[test]
    fn formats_annotations_unary_values_and_attached_comments() {
        let source = "function @extern(\"native_tick\")tick(value:i32):i32; enum Phase{Menu// initial\nPlaying} function main():i32{/* first\n * second\n */let value:i32=2*-3;return value;} // entry\n";
        let expected = "function @extern(\"native_tick\") tick(value: i32): i32;\n\nenum Phase {\n    Menu, // initial\n    Playing,\n}\n\nfunction main(): i32 {\n    /* first\n * second\n */\n    let value: i32 = 2 * -3;\n    return value;\n} // entry\n";
        assert_eq!(format_source(source).expect("format"), expected);
        assert_eq!(format_source(&expected).expect("reformat"), expected);
    }

    #[test]
    fn preserves_canonical_effect_attribute_placement_and_regions() {
        let source = "function @effects(state.enemies,state.projectiles)tick():void{return;}";
        let expected =
            "function @effects(state.enemies, state.projectiles) tick(): void {\n    return;\n}\n";
        assert_eq!(format_source(source).expect("format effects"), expected);
        assert_eq!(format_source(expected).expect("reformat effects"), expected);
    }

    #[test]
    fn preserves_effects_and_string_results_on_specialized_tests() {
        let source = "test @effects(state.enemies,state.projectiles)`damage resolves`():string{if(false){return \"damage should resolve\";}return \"\";}";
        let formatted = format_source(source).expect("format test");
        assert_eq!(format_source(&formatted).expect("reformat test"), formatted);
        for text in [source, formatted.as_str()] {
            let (lowered, tests) = super::super::parser::rewrite_top_level_test_declarations(text)
                .expect("test remains a valid specialized function");
            assert_eq!(tests[0].display_name, "damage resolves");
            assert_eq!(tests[0].return_type_name, "string");
            let functions = super::super::parser::parse_top_level_functions(&lowered).unwrap();
            let effects = functions[0]
                .annotations
                .iter()
                .find(|a| a.name == "effects")
                .unwrap();
            assert_eq!(
                effects
                    .arguments
                    .iter()
                    .map(|a| a.text.as_str())
                    .collect::<Vec<_>>(),
                vec!["state.enemies", "state.projectiles"]
            );
        }
    }

    #[test]
    fn formats_nested_generic_angles_and_inferred_calls_without_touching_comparisons() {
        let source = "struct Buffer<T:type,N:i32>{values:T[N];} function clear(value:Buffer<Buffer<T,N>>):void{return;} function main():void{clear(buffer);if(1<2){return;}}";
        let formatted = format_source(source).expect("format generics");
        assert!(formatted.contains("struct Buffer<T: type, N: i32> {"));
        assert!(formatted.contains("function clear(value: Buffer<Buffer<T, N>>): void {"));
        assert!(formatted.contains("clear(buffer);"));
        assert!(formatted.contains("if (1 < 2) {"));
        assert_eq!(
            format_source(&formatted).expect("reformat generics"),
            formatted
        );

        let ranges = generic_angle_ranges(source).expect("classify generic angles");
        assert!(ranges.iter().any(|range| &source[range.clone()] == "<"));
        assert!(ranges.iter().any(|range| &source[range.clone()] == ">"));
        let comparison_start = source.find("1<2").expect("comparison");
        assert!(!ranges
            .iter()
            .any(|range| range.start == comparison_start + 1));

        let comparisons = "function reserve(): void { if (run < 0 || run >= limit) { return; } }";
        let formatted_comparisons = format_source(comparisons).expect("format comparisons");
        assert!(formatted_comparisons.contains("run < 0 || run >= limit"));
    }

    #[test]
    fn formats_struct_literals_on_one_line_and_idempotently() {
        let source = "struct P{x:i32;y:i32;}
global p:P;
function main():i32{
p=P{x:1,   y : -2};
p = P {
 x: 3,
 y: 4,
};
if(p.x==1){p.y=0;}else{p.y=1;}
return 0;
}
";
        let formatted = format_source(source).expect("format struct literals");
        assert!(
            formatted.contains(
                "    p = P { x: 1, y: -2 };
"
            ),
            "{formatted}"
        );
        assert!(
            formatted.contains(
                "    p = P { x: 3, y: 4, };
"
            ),
            "{formatted}"
        );
        assert!(
            formatted.contains(
                "    } else {
"
            ),
            "{formatted}"
        );
        assert_eq!(
            format_source(&formatted).expect("reformat struct literals"),
            formatted
        );
    }

    #[test]
    fn formats_scalar_field_defaults_canonically_and_idempotently() {
        let source = "enum Mode{Ready,Active} const BASE:i32=4; struct Settings<N:i32>{score:i32=BASE+N;enabled:bool=true;mode:Mode=Mode.Ready;} global defaults{limit:i32=BASE+1;active:bool=false;}";
        let formatted = format_source(source).expect("format field defaults");
        assert!(formatted.contains("score: i32 = BASE + N;"), "{formatted}");
        assert!(formatted.contains("enabled: bool = true;"), "{formatted}");
        assert!(
            formatted.contains("mode: Mode = Mode.Ready;"),
            "{formatted}"
        );
        assert!(formatted.contains("limit: i32 = BASE + 1;"), "{formatted}");
        assert!(formatted.contains("active: bool = false;"), "{formatted}");
        assert_eq!(
            format_source(&formatted).expect("reformat field defaults"),
            formatted,
            "field initializer tokens should have one canonical spelling"
        );
        let parsed = super::super::parser::parse_top_level_type_layout(&formatted)
            .expect("formatted defaults remain parseable");
        assert_eq!(
            parsed.structs[0].fields[0]
                .initializer
                .as_ref()
                .unwrap()
                .expression,
            "BASE + N"
        );
        assert_eq!(
            parsed.global_blocks[0].fields[0]
                .initializer
                .as_ref()
                .unwrap()
                .expression,
            "BASE + 1"
        );
    }

    #[test]
    fn formats_constant_group_members_and_comments_idempotently() {
        let source = "const SIZES{SMALL:i32=2;// small size\nLARGE:i32=8;}function main():i32{return SIZES.SMALL;}";
        let expected = "const SIZES {\n    SMALL: i32 = 2; // small size\n    LARGE: i32 = 8;\n}\n\nfunction main(): i32 {\n    return SIZES.SMALL;\n}\n";
        let formatted = format_source(source).expect("format constant group");
        assert_eq!(formatted, expected);
        assert_eq!(
            format_source(&formatted).expect("reformat constant group"),
            expected
        );
        let parsed = super::super::parser::parse_top_level_type_layout(&formatted)
            .expect("formatted constant group remains parseable");
        assert_eq!(parsed.const_groups[0].name, "SIZES");
        assert_eq!(parsed.const_groups[0].members[0].name, "SMALL");
        assert_eq!(parsed.const_groups[0].members[0].value_text, "2");
    }

    #[test]
    fn keeps_shift_tokens_whole_while_formatting_bitwise_expressions() {
        let source = "function main(): i32 { return (1<<3) | (8>>1); }";
        let formatted = format_source(source).expect("format bitwise expression");
        assert!(formatted.contains("(1 << 3) | (8 >> 1)"), "{formatted}");
        assert_eq!(
            format_source(&formatted).expect("reformat bitwise expression"),
            formatted
        );

        let parenthesized_operands = format_source(
            "function main(): i32 { return value&(mask)^(bits)|(flags)<<(left)>>(right); }",
        )
        .expect("format bitwise operators before parenthesized operands");
        assert!(
            parenthesized_operands
                .contains("value & (mask) ^ (bits) | (flags) << (left) >> (right)"),
            "{parenthesized_operands}"
        );

        let existing_spacing = format_source(
            "function main(): i32 { let value: i32 = 0; value=(1); return value+(1)-(2); }",
        )
        .expect("preserve arithmetic and assignment spacing");
        assert!(
            existing_spacing.contains("value =(1);"),
            "{existing_spacing}"
        );
        assert!(
            existing_spacing.contains("return value +(1) -(2);"),
            "{existing_spacing}"
        );
    }

    #[test]
    fn keeps_commented_imports_in_one_group() {
        let source = "import\"a.stasis\";// first\nimport \"b.stasis\";/* second */\nfunction main():i32{return 0;}";
        let expected = "import \"a.stasis\"; // first\nimport \"b.stasis\"; /* second */\n\nfunction main(): i32 {\n    return 0;\n}\n";
        assert_eq!(format_source(source).expect("format"), expected);
        assert_eq!(format_source(&expected).expect("reformat"), expected);
    }

    #[test]
    fn adds_trailing_enum_commas_before_attached_comments() {
        let source = "enum Phase{Ready Running=4// active\n,Finished/* done */}";
        let expected =
            "enum Phase {\n    Ready,\n    Running = 4, // active\n    Finished, /* done */\n}\n";
        assert_eq!(format_source(source).expect("format"), expected);
        assert_eq!(format_source(&expected).expect("reformat"), expected);
    }

    #[test]
    fn groups_globals_and_fields_and_keeps_braced_items_separated() {
        let source = "global first:i32;\n\n\nglobal second:i32;\n\nstruct Pair {\n    left:i32;\n\n    right:i32;\n}\n\n// entry\n\nexport function main():i32 {\n\n    // setup\n\n    let value:i32=first;\n\n\n    value+=second;\n\n    return value;\n\n}\n\ntest `pair total`():bool {\n    let total:i32=main();\n\n    if(total>0){\n\n        return true;\n    }\n\n\n    return total>=0;\n}\n";
        let expected = "global first: i32;\nglobal second: i32;\n\nstruct Pair {\n    left: i32;\n    right: i32;\n}\n\n// entry\n\nexport function main(): i32 {\n    // setup\n\n    let value: i32 = first;\n\n    value += second;\n\n    return value;\n}\n\ntest `pair total`(): bool {\n    let total: i32 = main();\n\n    if (total > 0) {\n        return true;\n    }\n\n    return total >= 0;\n}\n";
        assert_eq!(format_source(source).expect("format"), expected);
        assert_eq!(format_source(&expected).expect("reformat"), expected);
    }

    #[test]
    fn staged_repository_stasis_sources_are_formatted() {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tracked = Command::new("git")
            .args([
                "diff",
                "--cached",
                "--name-only",
                "--diff-filter=ACMR",
                "-z",
                "--",
                ":(glob)**/*.stasis",
            ])
            .current_dir(&repository)
            .output()
            .expect("list staged repository Stasis sources");
        assert!(tracked.status.success(), "git diff --cached failed");
        let files = tracked
            .stdout
            .split(|byte| *byte == 0)
            .filter(|path| path.ends_with(b".stasis"))
            .collect::<Vec<_>>();
        for path in files {
            let path = std::str::from_utf8(path).expect("UTF-8 repository path");
            let staged = Command::new("git")
                .args(["show", &format!(":{path}")])
                .current_dir(&repository)
                .output()
                .unwrap_or_else(|error| panic!("failed to read staged {path}: {error}"));
            assert!(staged.status.success(), "failed to read staged {path}");
            let source = String::from_utf8(staged.stdout)
                .unwrap_or_else(|error| panic!("staged source is not UTF-8 for {path}: {error}"));
            let formatted = format_source(&source)
                .unwrap_or_else(|error| panic!("failed to format {path}: {error}"));
            assert_eq!(
                source, formatted,
                "staged repository source is not canonically formatted: {path}"
            );
            assert_eq!(
                format_source(&formatted).expect("reformat corpus file"),
                formatted,
                "formatter was not idempotent for {path}"
            );
        }
    }

    #[test]
    fn formats_repository_stasis_corpus_idempotently() {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        for relative in [
            "src",
            "samples",
            "tests/stasis",
            "tools/fixtures",
            "mobile/android/app/src/main/assets",
        ] {
            collect_stasis_files(&repository.join(relative), &mut files);
        }
        assert!(!files.is_empty(), "expected repository Stasis fixtures");
        for path in files {
            let source = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
            let formatted = format_source(&source)
                .unwrap_or_else(|error| panic!("failed to format {}: {error}", path.display()));
            assert_eq!(
                format_source(&formatted).expect("reformat corpus file"),
                formatted,
                "formatter was not idempotent for {}",
                path.display()
            );
        }
    }

    fn collect_stasis_files(root: &Path, files: &mut Vec<PathBuf>) {
        if !root.is_dir() {
            return;
        }
        for entry in fs::read_dir(root).expect("read corpus directory") {
            let entry = entry.expect("read corpus entry");
            let file_type = entry.file_type().expect("read corpus file type");
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                collect_stasis_files(&path, files);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "stasis")
            {
                files.push(path);
            }
        }
    }
}
