use crate::error::{Span, SparError};
use crate::token::{keyword_or_ident, SpannedToken, Token};

#[derive(Debug, Clone)]
pub struct CommentTrivia {
    pub text: String,
    pub line: u32,
    pub is_trailing: bool,
    /// Byte offset of the comment's first character in the lexed source.
    pub start: usize,
}

fn is_shell_result_function_header(tokens: &[SpannedToken]) -> bool {
    let Some(arrow) = tokens.iter().rposition(|token| token.token == Token::Arrow) else {
        return false;
    };
    let tail = &tokens[arrow + 1..];
    matches!(tail.first().map(|token| &token.token), Some(Token::Ident(name)) if name == "ShellResult")
        && matches!(tail.last().map(|token| &token.token), Some(Token::Gt))
}

pub struct Lexer<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: u32,
    col: u32,
    last_token_line: u32,
    comments: Vec<CommentTrivia>,
    shebang: Option<String>,
}

/// Turns command statements in a native shell block into the existing
/// `command ...;` expression form while leaving ordinary Spar statements
/// untouched.  A shell command is terminated by its top-level `;`, not by a
/// physical newline, so both of these are one command:
///
/// ```text
/// printf "%s\\n"
///     one
///     two;
///
/// printf "%s\\n" \\
///     one \\
///     two;
/// ```
///
/// The previous implementation classified every physical line independently.
/// That made continuation lines of perfectly ordinary Spar constructs (list
/// literals, named calls, multi-line conditions) turn into shell words.  This
/// normalizer tracks an in-progress Spar statement or command until its real
/// syntactic terminator is reached.
#[allow(dead_code)] // kept for callers that only need the normalized text
fn normalize_shell_body(body: &str) -> String {
    normalize_shell_body_tracked(body, false).0
}

/// Like `normalize_shell_body`, also returning the byte ranges of the
/// `~ ` prefixes it inserted (needed to map a lex error in the
/// normalized text back onto the original when no tokens exist to show them).
fn normalize_shell_body_tracked(
    body: &str,
    optional_semicolons: bool,
) -> (String, Vec<(usize, usize)>) {
    let mut inserted: Vec<(usize, usize)> = Vec::new();
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PendingKind {
        SparStatement,
        SparControlHeader,
        NativeCommand,
    }

    // `if x { echo a; } else { echo b; }` on one line: give each block its
    // own lines so the statements inside are classified like any others.
    let expanded = split_inline_blocks(body);
    let body = expanded.as_str();

    let mut output = String::with_capacity(body.len() + 32);
    let mut pending = String::new();
    let mut pending_kind: Option<PendingKind> = None;
    let mut pending_indent = String::new();
    // A trailing `// comment` on a native command line. It is held back so
    // it cannot hide the command's `;` terminator, then re-attached after
    // the finished command.
    let mut pending_comment = String::new();

    let all_lines: Vec<&str> = body.split_inclusive('\n').collect();
    // Indent of the first line of the statement or command in progress.
    let mut pending_first_indent = 0_usize;

    for (line_index, raw_line) in all_lines.iter().copied().enumerate() {
        let (line, had_newline) = raw_line
            .strip_suffix('\n')
            .map_or((raw_line, false), |line| (line, true));
        let trimmed = line.trim_start();
        // With optional semicolons, a line also ends its statement when the
        // next code line is not indented deeper than the statement's first line.
        let next_is_continuation = |first_indent: usize| {
            next_code_line_indent(&all_lines[line_index + 1..])
                .is_some_and(|indent| indent > first_indent)
        };

        match pending_kind {
            Some(PendingKind::SparStatement) => {
                pending.push_str(line);
                if had_newline {
                    pending.push('\n');
                }
                if optional_semicolons
                    && !spar_statement_complete(&pending)
                    && spar_statement_ends_at_line_end(&pending)
                    && !next_is_continuation(pending_first_indent)
                {
                    insert_statement_terminator(&mut pending);
                }
                if spar_statement_complete(&pending) {
                    output.push_str(&pending);
                    pending.clear();
                    pending_kind = None;
                }
                continue;
            }
            Some(PendingKind::SparControlHeader) => {
                pending.push_str(line);
                if had_newline {
                    pending.push('\n');
                }
                if spar_control_header_complete(&pending) {
                    output.push_str(&pending);
                    pending.clear();
                    pending_kind = None;
                }
                continue;
            }
            Some(PendingKind::NativeCommand) => {
                let (code, comment) = split_trailing_line_comment(line);
                let explicit_continuation = trailing_unquoted_backslash(code.trim()).is_some();
                append_native_command_line(&mut pending, code);
                hold_comment(&mut pending_comment, comment);
                if native_command_complete(&pending)
                    || (optional_semicolons
                        && !explicit_continuation
                        && native_command_ends_at_line_end(&pending)
                        && !next_is_continuation(pending_first_indent))
                {
                    output.push_str(&pending_indent);
                    let base = output.len();
                    output.push_str(&prefix_native_command_segments(
                        &pending,
                        base,
                        &mut inserted,
                    ));
                    output.push_str(&std::mem::take(&mut pending_comment));
                    if had_newline {
                        output.push('\n');
                    }
                    pending.clear();
                    pending_indent.clear();
                    pending_kind = None;
                }
                continue;
            }
            None => {}
        }

        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('#')
            || trimmed.starts_with('}')
        {
            output.push_str(line);
            if had_newline {
                output.push('\n');
            }
            continue;
        }

        if is_spar_control_header(trimmed) {
            pending.push_str(line);
            if had_newline {
                pending.push('\n');
            }
            if spar_control_header_complete(&pending) {
                output.push_str(&pending);
                pending.clear();
            } else {
                pending_kind = Some(PendingKind::SparControlHeader);
            }
            continue;
        }

        pending_first_indent = line.len() - trimmed.len();

        if is_spar_shell_statement_start(trimmed) {
            pending.push_str(line);
            if had_newline {
                pending.push('\n');
            }
            if optional_semicolons
                && !spar_statement_complete(&pending)
                && spar_statement_ends_at_line_end(&pending)
                && !next_is_continuation(pending_first_indent)
            {
                insert_statement_terminator(&mut pending);
            }
            if spar_statement_complete(&pending) {
                output.push_str(&pending);
                pending.clear();
            } else {
                pending_kind = Some(PendingKind::SparStatement);
            }
            continue;
        }

        let indent_len = line.len() - trimmed.len();
        pending_indent.push_str(&line[..indent_len]);
        let (code, comment) = split_trailing_line_comment(trimmed);
        let explicit_continuation = trailing_unquoted_backslash(code.trim()).is_some();
        append_native_command_line(&mut pending, code);
        hold_comment(&mut pending_comment, comment);
        if native_command_complete(&pending)
            || (optional_semicolons
                && !explicit_continuation
                && native_command_ends_at_line_end(&pending)
                && !next_is_continuation(pending_first_indent))
        {
            output.push_str(&pending_indent);
            let base = output.len();
            output.push_str(&prefix_native_command_segments(
                &pending,
                base,
                &mut inserted,
            ));
            output.push_str(&std::mem::take(&mut pending_comment));
            if had_newline {
                output.push('\n');
            }
            pending.clear();
            pending_indent.clear();
        } else {
            pending_kind = Some(PendingKind::NativeCommand);
        }
    }

    // Leave malformed/incomplete source for the ordinary lexer/parser to
    // diagnose rather than silently dropping it from the normalized block.
    if !pending.is_empty() {
        match pending_kind {
            Some(PendingKind::NativeCommand) => {
                output.push_str(&pending_indent);
                if !is_marker_segment(pending.trim()) {
                    inserted.push((output.len(), output.len() + "~ ".len()));
                    output.push_str("~ ");
                }
                output.push_str(pending.trim());
                output.push_str(&pending_comment);
            }
            _ => output.push_str(&pending),
        }
    }

    (output, inserted)
}

/// Maps byte offsets in a normalized shell body back to the original body.
///
/// Normalization only ever inserts text (`~ ` prefixes, `;`/`&`
/// terminators), re-flows whitespace, and drops explicit `\` line
/// continuations; every other non-whitespace character survives in order.
/// That lets the two texts be aligned on their non-whitespace characters.
struct NormalizedOffsets {
    /// For each byte of the normalized text, the original offset of that
    /// character, or `None` for inserted text and whitespace.
    mapped: Vec<Option<usize>>,
}

impl NormalizedOffsets {
    fn new(original: &str, normalized: &str, inserted: &[(usize, usize)]) -> Self {
        let mut mapped = vec![None; normalized.len() + 1];
        let mut source = original
            .char_indices()
            .filter(|(_, ch)| !ch.is_whitespace())
            .peekable();
        for (index, ch) in normalized.char_indices() {
            if ch.is_whitespace()
                || inserted
                    .iter()
                    .any(|(start, end)| index >= *start && index < *end)
            {
                continue;
            }
            while let Some(&(source_index, source_ch)) = source.peek() {
                if source_ch == ch {
                    mapped[index] = Some(source_index);
                    source.next();
                    break;
                }
                if ch == ';' {
                    break; // an inserted terminator
                }
                source.next(); // a dropped character, e.g. a `\` continuation
            }
        }
        Self { mapped }
    }

    /// Original `[start, end)` for a token spanning `[start, end)` of the
    /// normalized text.
    fn original_range(&self, original: &str, start: usize, end: usize) -> (usize, usize) {
        let first = (start..end.min(self.mapped.len()))
            .find_map(|index| self.mapped[index])
            .unwrap_or(original.len());
        let last = (start..end.min(self.mapped.len()))
            .rev()
            .find_map(|index| self.mapped[index])
            .map(|index| index + original[index..].chars().next().map_or(1, char::len_utf8))
            .unwrap_or(first);
        (first, last.max(first))
    }

    fn line_col(&self, original: &str, offset: usize, body_line: u32, body_col: u32) -> (u32, u32) {
        let before = &original[..offset.min(original.len())];
        let newlines = before.matches('\n').count() as u32;
        let line = body_line + newlines;
        let col = match before.rfind('\n') {
            Some(at) => before[at + 1..].chars().count() as u32 + 1,
            None => body_col + before.chars().count() as u32,
        };
        (line, col)
    }
}

/// Re-anchors a lex error raised while lexing normalized shell-body text
/// onto the original source.
fn remap_nested_lex_error(
    error: SparError,
    offsets: &NormalizedOffsets,
    original: &str,
    body_start: usize,
    body_line: u32,
    body_col: u32,
) -> SparError {
    let SparError::LexError { message, span } = error else {
        return error;
    };
    let (start, end) = offsets.original_range(original, span.start, span.end);
    let (line, col) = offsets.line_col(original, start, body_line, body_col);
    SparError::LexError {
        message,
        span: Span::new(
            body_start + start,
            body_start + end.max(start + 1),
            line,
            col,
        ),
    }
}

/// Appends one physical line to an in-progress native command.  Native Spar
/// commands are semicolon terminated, so an ordinary newline is whitespace.
/// A Bash-style `\\` immediately before the newline is accepted as explicit
/// continuation sugar and is removed instead of becoming a literal argv word.
fn append_native_command_line(command: &mut String, line: &str) {
    let mut text = line.trim();
    if let Some(without_slash) = trailing_unquoted_backslash(text) {
        text = without_slash.trim_end();
    }
    if !command.is_empty() && !command.ends_with(char::is_whitespace) {
        command.push(' ');
    }
    command.push_str(text);
    command.push(' ');
}

fn trailing_unquoted_backslash(text: &str) -> Option<&str> {
    let trimmed = text.trim_end();
    if !trimmed.ends_with('\\') {
        return None;
    }
    let mut quote = None;
    let mut escaped = false;
    let mut last_backslash = None;
    for (index, ch) in trimmed.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            if quote == Some('\'') {
                continue;
            }
            escaped = true;
            last_backslash = Some(index);
            continue;
        }
        if matches!(ch, '\'' | '"') {
            quote = if quote == Some(ch) {
                None
            } else if quote.is_none() {
                Some(ch)
            } else {
                quote
            };
        }
    }
    (quote.is_none() && last_backslash == Some(trimmed.len() - 1))
        .then(|| &trimmed[..trimmed.len() - 1])
}

fn is_marker_segment(segment: &str) -> bool {
    segment
        .strip_prefix('~')
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn prefix_native_command_segments(
    line: &str,
    base: usize,
    inserted: &mut Vec<(usize, usize)>,
) -> String {
    let mut output = String::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    let mut paren_depth = 0_u32;
    let bytes = line.as_bytes();
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if matches!(ch, '\'' | '"') {
            quote = if quote == Some(ch) {
                None
            } else if quote.is_none() {
                Some(ch)
            } else {
                quote
            };
            continue;
        }
        if quote.is_none() {
            if ch == '(' && index > 0 && bytes.get(index.wrapping_sub(1)) == Some(&b'$') {
                paren_depth += 1;
                continue;
            }
            if ch == ')' && paren_depth > 0 {
                paren_depth -= 1;
                continue;
            }
        }
        if quote.is_some() || paren_depth != 0 {
            continue;
        }

        if ch == ';' {
            let segment = line[start..index].trim();
            if !segment.is_empty() {
                if !is_marker_segment(segment) {
                    inserted.push((base + output.len(), base + output.len() + "~ ".len()));
                    output.push_str("~ ");
                }
                output.push_str(segment);
                output.push(';');
            }
            start = index + 1;
            continue;
        }

        // A single top-level '&' is a list terminator, just like in an
        // ordinary Unix shell.  Do not split logical '&&' or '&>'/'&>>'.
        if ch == '&'
            && bytes.get(index.wrapping_sub(1)) != Some(&b'&')
            && bytes.get(index.wrapping_sub(1)) != Some(&b'>')
            && bytes.get(index + 1) != Some(&b'&')
            && bytes.get(index + 1) != Some(&b'>')
        {
            let segment = line[start..index].trim();
            if !segment.is_empty() {
                if !is_marker_segment(segment) {
                    inserted.push((base + output.len(), base + output.len() + "~ ".len()));
                    output.push_str("~ ");
                }
                output.push_str(segment);
                output.push_str(" &;");
            }
            start = index + 1;
        }
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        if !is_marker_segment(tail) {
            inserted.push((base + output.len(), base + output.len() + "~ ".len()));
            output.push_str("~ ");
        }
        output.push_str(tail);
        if !tail.ends_with(';') {
            output.push(';');
        }
    }
    output
}

/// Indent width of the first line that holds code (not blank, not a comment).
fn next_code_line_indent(lines: &[&str]) -> Option<usize> {
    lines.iter().find_map(|line| {
        let trimmed = line.trim_start();
        let is_code = !(trimmed.trim_end().is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('#'));
        is_code.then(|| line.len() - trimmed.len())
    })
}

/// True when the text has an unclosed quote, paren, bracket or brace.
fn has_open_nesting(source: &str) -> bool {
    let mut quote = None;
    let mut escaped = false;
    let (mut paren, mut bracket, mut brace) = (0_i32, 0_i32, 0_i32);
    for ch in source.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if matches!(ch, '\'' | '"') {
            quote = if quote == Some(ch) {
                None
            } else if quote.is_none() {
                Some(ch)
            } else {
                quote
            };
            continue;
        }
        if quote.is_some() {
            continue;
        }
        match ch {
            '(' => paren += 1,
            ')' => paren -= 1,
            '[' => bracket += 1,
            ']' => bracket -= 1,
            '{' => brace += 1,
            '}' => brace -= 1,
            _ => {}
        }
    }
    quote.is_some() || paren > 0 || bracket > 0 || brace > 0
}

/// A native command whose text so far could end here: nothing is left open
/// and it does not end in a pipe or `&&`/`||` that wants a right-hand side.
fn native_command_ends_at_line_end(source: &str) -> bool {
    let text = source.trim_end();
    !has_open_nesting(text) && !(text.ends_with('|') || text.ends_with("&&"))
}

/// Same for a Spar statement line that lacks its `;`.
fn spar_statement_ends_at_line_end(source: &str) -> bool {
    let text = strip_line_comments(source);
    let text = text.trim_end();
    !text.is_empty()
        && !has_open_nesting(text)
        && !text.ends_with(['+', '-', '*', '/', '%', '=', ',', '.', '<', '&', '|', ':'])
}

/// Adds the missing `;` to the last line of `statement`, before any
/// trailing `// comment`.
fn insert_statement_terminator(statement: &mut String) {
    let had_newline = statement.ends_with('\n');
    if had_newline {
        statement.pop();
    }
    let line_start = statement.rfind('\n').map_or(0, |at| at + 1);
    let (code, _) = split_trailing_line_comment(&statement[line_start..]);
    let at = line_start + code.len();
    statement.insert(at, ';');
    if had_newline {
        statement.push('\n');
    }
}

fn native_command_complete(source: &str) -> bool {
    if last_top_level_semicolon(source).is_some_and(|index| source[index + 1..].trim().is_empty()) {
        return true;
    }
    top_level_background_terminator(source)
        .is_some_and(|index| source[index + 1..].trim().is_empty())
}

fn top_level_background_terminator(source: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut quote = None;
    let mut escaped = false;
    let mut paren = 0_u32;
    let mut bracket = 0_u32;
    let mut brace = 0_u32;
    let mut last = None;
    for (index, ch) in source.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if matches!(ch, '\'' | '"') {
            quote = if quote == Some(ch) {
                None
            } else if quote.is_none() {
                Some(ch)
            } else {
                quote
            };
            continue;
        }
        if quote.is_some() {
            continue;
        }
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            '&' if paren == 0
                && bracket == 0
                && brace == 0
                && bytes.get(index.wrapping_sub(1)) != Some(&b'&')
                && bytes.get(index.wrapping_sub(1)) != Some(&b'>')
                && bytes.get(index + 1) != Some(&b'&')
                && bytes.get(index + 1) != Some(&b'>') =>
            {
                last = Some(index)
            }
            _ => {}
        }
    }
    last
}

/// Re-flows control-flow lines that hold their block on the same line
/// (`if a { x; } else { y; }`) onto separate lines. Only whitespace is
/// added, so source offsets still line up. Lines that are not control flow,
/// and quoted text, `${...}` and `$(...)`, are left alone.
fn split_inline_blocks(body: &str) -> String {
    let mut out = String::with_capacity(body.len() + 16);
    for raw_line in body.split_inclusive('\n') {
        let (line, newline) = match raw_line.strip_suffix('\n') {
            Some(line) => (line, "\n"),
            None => (raw_line, ""),
        };
        let trimmed = line.trim_start();
        let is_control = ["if", "for", "try", "else", "catch"]
            .iter()
            .any(|keyword| starts_with_keyword(trimmed, keyword))
            || trimmed.starts_with('}');
        if !is_control || !has_inline_block_content(trimmed) {
            out.push_str(raw_line);
            continue;
        }
        let indent = &line[..line.len() - trimmed.len()];
        out.push_str(indent);
        let mut quote = None;
        let mut escaped = false;
        let mut interpolation = 0_u32;
        let mut parens = 0_u32;
        let chars: Vec<char> = trimmed.chars().collect();
        let mut index = 0;
        while index < chars.len() {
            let ch = chars[index];
            let previous = index.checked_sub(1).map(|at| chars[at]);
            if escaped {
                escaped = false;
                out.push(ch);
            } else if ch == '\\' && quote != Some('\'') {
                escaped = true;
                out.push(ch);
            } else if matches!(ch, '\'' | '"') {
                quote = if quote == Some(ch) {
                    None
                } else if quote.is_none() {
                    Some(ch)
                } else {
                    quote
                };
                out.push(ch);
            } else if quote.is_some() {
                out.push(ch);
            } else if ch == '$' && chars.get(index + 1) == Some(&'{') {
                interpolation += 1;
                out.push_str("${");
                index += 1;
            } else if ch == '(' {
                parens += 1;
                out.push(ch);
            } else if ch == ')' {
                parens = parens.saturating_sub(1);
                out.push(ch);
            } else if ch == '}' && interpolation > 0 {
                interpolation -= 1;
                out.push(ch);
            } else if ch == '{' && interpolation == 0 && parens == 0 && previous != Some('$') {
                out.push('{');
                if chars[index + 1..].iter().any(|c| !c.is_whitespace()) {
                    out.push('\n');
                    out.push_str(indent);
                }
            } else if ch == '}' && interpolation == 0 && parens == 0 {
                // Close on its own line, then keep `} else {` / `} catch e {`
                // together on the following line.
                if !out.trim_end_matches(' ').ends_with('\n')
                    && !out[out.rfind('\n').map_or(0, |i| i + 1)..]
                        .trim()
                        .is_empty()
                {
                    out.push('\n');
                    out.push_str(indent);
                }
                out.push('}');
                let rest: String = chars[index + 1..].iter().collect();
                let rest_trimmed = rest.trim_start();
                if !rest_trimmed.is_empty()
                    && !starts_with_keyword(rest_trimmed, "else")
                    && !starts_with_keyword(rest_trimmed, "catch")
                    && !rest_trimmed.starts_with(';')
                {
                    out.push('\n');
                    out.push_str(indent);
                }
            } else {
                out.push(ch);
            }
            index += 1;
        }
        out.push_str(newline);
    }
    out
}

/// Whether a control-flow line carries statements after its `{` or a `}`
/// followed by more text — that is, whether it needs splitting at all.
fn has_inline_block_content(line: &str) -> bool {
    let after_first_brace = match line.find('{') {
        Some(at) => &line[at + 1..],
        None => return false,
    };
    after_first_brace.chars().any(|c| !c.is_whitespace())
}

/// Splits a trailing `// comment` (outside quotes, starting a word) off a
/// native command line. `http://host` is a word, not a comment.
fn split_trailing_line_comment(line: &str) -> (&str, &str) {
    let mut quote = None;
    let mut escaped = false;
    let mut previous: Option<char> = None;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
        } else if matches!(ch, '\'' | '"') {
            quote = if quote == Some(ch) {
                None
            } else if quote.is_none() {
                Some(ch)
            } else {
                quote
            };
        } else if quote.is_none()
            && ch == '/'
            && line[index + 1..].starts_with('/')
            && previous.is_none_or(|p| p.is_whitespace() || p == ';')
        {
            return (line[..index].trim_end(), &line[index..]);
        }
        previous = Some(ch);
    }
    (line, "")
}

/// Queues `comment` behind a pending native command. The first rides the
/// command's line; any further one (a multi-line command) goes on its own
/// line, since a `//` comment runs to end of line.
fn hold_comment(pending_comment: &mut String, comment: &str) {
    if comment.is_empty() {
        return;
    }
    pending_comment.push(if pending_comment.is_empty() {
        ' '
    } else {
        '\n'
    });
    pending_comment.push_str(comment);
}

fn spar_statement_complete(source: &str) -> bool {
    // A trailing `// comment` after the `;` must not make the statement look
    // unfinished, or the next line gets swallowed into it.
    let source = strip_line_comments(source);
    last_top_level_semicolon(&source).is_some_and(|index| source[index + 1..].trim().is_empty())
}

/// Removes `//` line comments that sit outside quoted strings, keeping the
/// line breaks.
fn strip_line_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut quote = None;
    let mut escaped = false;
    let mut in_comment = false;
    let mut previous = None;
    for ch in source.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
                out.push(ch);
            }
            previous = Some(ch);
            continue;
        }
        if escaped {
            escaped = false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
        } else if matches!(ch, '\'' | '"') {
            quote = if quote == Some(ch) {
                None
            } else if quote.is_none() {
                Some(ch)
            } else {
                quote
            };
        } else if ch == '/' && quote.is_none() && previous == Some('/') {
            // Second slash of `//`: drop the first one already emitted.
            out.pop();
            in_comment = true;
            previous = Some(ch);
            continue;
        }
        out.push(ch);
        previous = Some(ch);
    }
    out
}

fn spar_control_header_complete(source: &str) -> bool {
    let mut quote = None;
    let mut escaped = false;
    let mut paren = 0_u32;
    let mut bracket = 0_u32;
    for ch in source.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if matches!(ch, '\'' | '"') {
            quote = if quote == Some(ch) {
                None
            } else if quote.is_none() {
                Some(ch)
            } else {
                quote
            };
            continue;
        }
        if quote.is_some() {
            continue;
        }
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            '{' if paren == 0 && bracket == 0 => return true,
            _ => {}
        }
    }
    false
}

fn last_top_level_semicolon(source: &str) -> Option<usize> {
    let mut quote = None;
    let mut escaped = false;
    let mut paren = 0_u32;
    let mut bracket = 0_u32;
    let mut brace = 0_u32;
    let mut last = None;
    for (index, ch) in source.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if matches!(ch, '\'' | '"') {
            quote = if quote == Some(ch) {
                None
            } else if quote.is_none() {
                Some(ch)
            } else {
                quote
            };
            continue;
        }
        if quote.is_some() {
            continue;
        }
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            ';' if paren == 0 && bracket == 0 && brace == 0 => last = Some(index),
            _ => {}
        }
    }
    last
}

fn is_spar_control_header(line: &str) -> bool {
    ["if", "for", "while", "loop", "try", "catch", "else"]
        .iter()
        .any(|keyword| starts_with_keyword(line, keyword))
}

pub(crate) fn is_spar_shell_statement_start(line: &str) -> bool {
    const SIMPLE_KEYWORDS: &[&str] = &["var", "const", "return", "break", "continue", "__shell"];
    if SIMPLE_KEYWORDS
        .iter()
        .any(|keyword| starts_with_keyword(line, keyword))
    {
        return true;
    }

    // `exec { ... }` / `exec __shell { ... }` is Spar; `exec printf ok` is the
    // exec builtin.
    if starts_with_keyword(line, "exec") {
        let rest = line["exec".len()..].trim_start();
        if rest.starts_with('{') || starts_with_keyword(rest, "__shell") {
            return true;
        }
    }

    looks_like_spar_call(line) || looks_like_spar_assignment(line)
}

pub(crate) fn starts_with_keyword(source: &str, keyword: &str) -> bool {
    source.starts_with(keyword)
        && source[keyword.len()..]
            .chars()
            .next()
            .is_none_or(|ch| !(ch.is_ascii_alphanumeric() || ch == '_'))
}

fn looks_like_spar_call(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    if !bytes
        .get(pos)
        .is_some_and(|byte| *byte == b'_' || byte.is_ascii_alphabetic())
    {
        return false;
    }
    loop {
        pos += 1;
        while bytes
            .get(pos)
            .is_some_and(|byte| *byte == b'_' || byte.is_ascii_alphanumeric())
        {
            pos += 1;
        }
        if bytes.get(pos..pos + 2) == Some(&b"::"[..]) {
            pos += 2;
            if !bytes
                .get(pos)
                .is_some_and(|byte| *byte == b'_' || byte.is_ascii_alphabetic())
            {
                return false;
            }
            continue;
        }
        break;
    }
    while bytes
        .get(pos)
        .is_some_and(|byte| byte.is_ascii_whitespace())
    {
        pos += 1;
    }
    bytes.get(pos) == Some(&b'(')
}

fn looks_like_spar_assignment(line: &str) -> bool {
    let Some(name_end) = line
        .char_indices()
        .take_while(|(_, ch)| *ch == '_' || ch.is_ascii_alphanumeric())
        .map(|(index, ch)| index + ch.len_utf8())
        .last()
    else {
        return false;
    };
    let rest = &line[name_end..];
    rest.starts_with(" = ") || rest.starts_with(" += ")
}

impl<'a> Lexer<'a> {
    pub fn new(source: &'a str) -> Self {
        let shebang = if source.starts_with("#!") && !source.starts_with("#![") {
            let end = source.find('\n').unwrap_or(source.len());
            Some(source[..end].trim_end_matches('\r').to_string())
        } else {
            None
        };
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
            last_token_line: 0,
            comments: Vec::new(),
            shebang,
        }
    }

    /// Tokenizes and stamps every token span with a `source_map` file id.
    pub fn tokenize_file(self, file: u32) -> Result<Vec<SpannedToken>, SparError> {
        let mut tokens = self.tokenize()?;
        for token in &mut tokens {
            token.span.file = file;
        }
        Ok(tokens)
    }

    /// A leading `#!...` line, if `source` started with one. Only valid to
    /// read before/alongside `tokenize()` — `Lexer::new` computes it
    /// up front from raw source, independent of tokenizing.
    pub fn shebang(&self) -> Option<&str> {
        self.shebang.as_deref()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    /// Consumes and returns the full UTF-8 character starting at the
    /// current position (which is always on a char boundary — every path
    /// through the lexer consumes either a full multi-byte character via
    /// this method or a single-byte ASCII character, never a partial
    /// sequence). Advancing byte-by-byte keeps `pos`/`line`/`col`
    /// bookkeeping identical to the single-byte-at-a-time path; only the
    /// decoded value differs from a raw `byte as char` cast, which is
    /// wrong for any byte >= 0x80.
    fn advance_char(&mut self) -> Option<char> {
        let ch = self.source[self.pos..].chars().next()?;
        for _ in 0..ch.len_utf8() {
            self.advance();
        }
        Some(ch)
    }

    fn span_at(&self, start: usize, start_line: u32, start_col: u32) -> Span {
        Span::new(start, self.pos, start_line, start_col)
    }

    fn skip_line_comment(&mut self) {
        while let Some(b) = self.peek() {
            if b == b'\n' {
                break;
            }
            self.advance();
        }
    }

    fn collect_line_comment(&mut self, text_start: usize, comment_line: u32) {
        self.skip_line_comment();
        let text = self.source[text_start..self.pos].trim_end().to_string();
        self.comments.push(CommentTrivia {
            text,
            line: comment_line,
            is_trailing: self.last_token_line == comment_line,
            start: text_start,
        });
    }

    fn skip_block_comment(&mut self, start: usize, line: u32, col: u32) -> Result<(), SparError> {
        loop {
            match self.peek() {
                None => {
                    return Err(SparError::LexError {
                        message: "unterminated block comment".to_string(),
                        span: Span::new(start, self.pos, line, col),
                    });
                }
                Some(b'*') if self.peek_at(1) == Some(b'/') => {
                    self.advance();
                    self.advance();
                    return Ok(());
                }
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn collect_block_comment(
        &mut self,
        text_start: usize,
        comment_line: u32,
        err_span_start: usize,
        err_line: u32,
        err_col: u32,
    ) -> Result<(), SparError> {
        let is_trailing = self.last_token_line == comment_line;
        self.skip_block_comment(err_span_start, err_line, err_col)?;
        let text = self.source[text_start..self.pos].to_string();
        self.comments.push(CommentTrivia {
            text,
            line: comment_line,
            is_trailing,
            start: text_start,
        });
        Ok(())
    }

    fn lex_string(
        &mut self,
        tokens: &mut Vec<SpannedToken>,
        start: usize,
        start_line: u32,
        start_col: u32,
    ) -> Result<(), SparError> {
        tokens.push(SpannedToken::new(
            Token::StringStart,
            Span::new(start, start, start_line, start_col),
        ));

        let mut fragment = String::new();

        loop {
            let frag_start = self.pos;
            let frag_line = self.line;
            let frag_col = self.col;

            match self.peek() {
                None => {
                    return Err(SparError::LexError {
                        message: "unterminated string".to_string(),
                        span: Span::new(frag_start, self.pos, frag_line, frag_col),
                    });
                }
                Some(b'\n') => {
                    return Err(SparError::LexError {
                        message: "unterminated string".to_string(),
                        span: Span::new(frag_start, self.pos, frag_line, frag_col),
                    });
                }
                Some(b'"') => {
                    self.advance();
                    tokens.push(SpannedToken::new(
                        Token::StringFragment(fragment),
                        Span::new(frag_start, self.pos, frag_line, frag_col),
                    ));
                    tokens.push(SpannedToken::new(
                        Token::StringEnd,
                        Span::new(self.pos, self.pos, self.line, self.col),
                    ));
                    return Ok(());
                }
                Some(b'$') if self.peek_at(1) == Some(b'{') => {
                    // emit current fragment (even if empty)
                    tokens.push(SpannedToken::new(
                        Token::StringFragment(fragment.clone()),
                        Span::new(frag_start, self.pos, frag_line, frag_col),
                    ));
                    fragment.clear();

                    self.advance(); // $
                    self.advance(); // {

                    let interp_span = Span::new(self.pos - 2, self.pos, self.line, self.col);
                    tokens.push(SpannedToken::new(Token::InterpolStart, interp_span));

                    let mut brace_depth: u32 = 1;
                    self.tokenize_interp(tokens, &mut brace_depth)?;

                    tokens.push(SpannedToken::new(
                        Token::InterpolEnd,
                        Span::new(self.pos, self.pos, self.line, self.col),
                    ));
                }
                Some(b'\\') => {
                    self.advance(); // backslash
                    match self.peek() {
                        Some(b'\\') => {
                            self.advance();
                            fragment.push('\\');
                        }
                        Some(b'"') => {
                            self.advance();
                            fragment.push('"');
                        }
                        Some(b'n') => {
                            self.advance();
                            fragment.push('\n');
                        }
                        Some(b'r') => {
                            self.advance();
                            fragment.push('\r');
                        }
                        Some(b't') => {
                            self.advance();
                            fragment.push('\t');
                        }
                        Some(_) => {
                            fragment.push('\\');
                            if let Some(ch) = self.advance_char() {
                                fragment.push(ch);
                            }
                        }
                        None => {
                            return Err(SparError::LexError {
                                message: "unterminated string".to_string(),
                                span: Span::new(frag_start, self.pos, frag_line, frag_col),
                            });
                        }
                    }
                }
                Some(_) => {
                    if let Some(ch) = self.advance_char() {
                        fragment.push(ch);
                    }
                }
            }
        }
    }

    fn tokenize_interp(
        &mut self,
        tokens: &mut Vec<SpannedToken>,
        brace_depth: &mut u32,
    ) -> Result<(), SparError> {
        loop {
            let start = self.pos;
            let line = self.line;
            let col = self.col;

            match self.peek() {
                None => {
                    return Err(SparError::LexError {
                        message: "unterminated string".to_string(),
                        span: Span::new(start, self.pos, line, col),
                    });
                }
                Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n') => {
                    self.advance();
                }
                Some(b'"') => {
                    self.advance();
                    self.lex_string(tokens, start, line, col)?;
                }
                Some(b'{') => {
                    self.advance();
                    *brace_depth += 1;
                    tokens.push(SpannedToken::new(
                        Token::LBrace,
                        self.span_at(start, line, col),
                    ));
                }
                Some(b'}') => {
                    self.advance();
                    *brace_depth -= 1;
                    if *brace_depth == 0 {
                        return Ok(());
                    }
                    tokens.push(SpannedToken::new(
                        Token::RBrace,
                        self.span_at(start, line, col),
                    ));
                }
                Some(b'/') if self.peek_at(1) == Some(b'/') => {
                    self.advance();
                    self.advance();
                    self.collect_line_comment(start, line);
                }
                Some(b'/') if self.peek_at(1) == Some(b'*') => {
                    self.advance();
                    self.advance();
                    self.collect_block_comment(start, line, start, line, col)?;
                }
                Some(c) => {
                    let tok = self.lex_single_token(c, start, line, col, false)?;
                    if let Some(t) = tok {
                        tokens.push(t);
                    }
                }
            }
        }
    }

    fn lex_single_token(
        &mut self,
        c: u8,
        start: usize,
        line: u32,
        col: u32,
        marker_ok: bool,
    ) -> Result<Option<SpannedToken>, SparError> {
        let tok = match c {
            b'+' => {
                self.advance();
                if self.peek() == Some(b'=') {
                    self.advance();
                    Token::PlusEq
                } else {
                    Token::Plus
                }
            }
            b'-' => {
                if self.peek_at(1) == Some(b'>') {
                    self.advance();
                    self.advance();
                    Token::Arrow
                } else {
                    self.advance();
                    Token::Minus
                }
            }
            b'*' => {
                self.advance();
                Token::Star
            }
            b'%' => {
                self.advance();
                Token::Percent
            }
            b'=' => {
                if self.peek_at(1) == Some(b'=') {
                    self.advance();
                    self.advance();
                    Token::EqEq
                } else if self.peek_at(1) == Some(b'>') {
                    self.advance();
                    self.advance();
                    Token::FatArrow
                } else {
                    self.advance();
                    Token::Eq
                }
            }
            b';' => {
                self.advance();
                Token::Semicolon
            }
            b',' => {
                self.advance();
                Token::Comma
            }
            b'(' => {
                self.advance();
                Token::LParen
            }
            b')' => {
                self.advance();
                Token::RParen
            }
            b'[' => {
                self.advance();
                Token::LBracket
            }
            b']' => {
                self.advance();
                Token::RBracket
            }

            b'?' => {
                self.advance();
                if self.peek() == Some(b'?') {
                    self.advance();
                    Token::QuestionQuestion
                } else {
                    Token::Question
                }
            }
            b':' => {
                self.advance();
                if self.peek() == Some(b':') {
                    self.advance();
                    Token::ColonColon
                } else {
                    Token::Colon
                }
            }
            b'.' => {
                self.advance();
                if self.peek() == Some(b'.') && self.peek_at(1) == Some(b'.') {
                    self.advance();
                    self.advance();
                    Token::DotDotDot
                } else {
                    Token::Dot
                }
            }
            b'/' => {
                self.advance();
                if self.peek() == Some(b'/') {
                    self.advance();
                    self.collect_line_comment(start, line);
                    return Ok(None);
                } else if self.peek() == Some(b'*') {
                    self.advance();
                    self.collect_block_comment(start, line, start, line, col)?;
                    return Ok(None);
                } else {
                    Token::Slash
                }
            }

            b'!' => {
                if self.peek_at(1) == Some(b'=') {
                    self.advance();
                    self.advance();
                    Token::NotEq
                } else {
                    self.advance();
                    Token::Bang
                }
            }
            b'<' => {
                if self.peek_at(1) == Some(b'=') {
                    self.advance();
                    self.advance();
                    Token::LtEq
                } else {
                    self.advance();
                    Token::Lt
                }
            }
            b'>' => {
                if self.peek_at(1) == Some(b'=') {
                    self.advance();
                    self.advance();
                    Token::GtEq
                } else {
                    self.advance();
                    Token::Gt
                }
            }
            b'&' => {
                if self.peek_at(1) == Some(b'&') {
                    self.advance();
                    self.advance();
                    Token::AndAnd
                } else {
                    return Err(SparError::LexError {
                        message: "unexpected '&' — did you mean '&&'?".into(),
                        span: self.span_at(start, line, col),
                    });
                }
            }
            b'|' => {
                if self.peek_at(1) == Some(b'>') {
                    self.advance();
                    self.advance();
                    Token::StructuredPipe
                } else if self.peek_at(1) == Some(b'|') {
                    self.advance();
                    self.advance();
                    Token::OrOr
                } else {
                    self.advance();
                    Token::Pipe
                }
            }

            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = self.read_ident();
                keyword_or_ident(s)
            }

            b'0'..=b'9' => self.read_number(start, line, col)?,

            b'#' if self.peek_at(1) == Some(b'!') && self.peek_at(2) == Some(b'[') => {
                self.advance();
                self.advance();
                self.advance();
                Token::HashBangBracket
            }

            b'#' if self.peek_at(1) == Some(b'[') => {
                self.advance();
                self.advance();
                Token::HashBracket
            }

            b'@' => {
                self.advance();
                Token::At
            }

            b'~' if marker_ok && matches!(self.peek_at(1), Some(b' ' | b'\t' | b'\r' | b'\n')) => {
                self.advance();
                Token::ShellMarker
            }

            _ => {
                let ch = self
                    .advance_char()
                    .expect("byte was peeked, char must decode");
                return Err(SparError::LexError {
                    message: format!("unexpected character '{ch}'"),
                    span: Span::new(start, self.pos, line, col),
                });
            }
        };

        Ok(Some(SpannedToken::new(tok, self.span_at(start, line, col))))
    }

    fn read_ident(&mut self) -> String {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == b'_' {
                self.advance();
            } else {
                break;
            }
        }
        self.source[start..self.pos].to_string()
    }

    fn read_number(&mut self, start: usize, line: u32, col: u32) -> Result<Token, SparError> {
        let num_start = self.pos;
        let radix = if self.peek() == Some(b'0') {
            match self.peek_at(1) {
                Some(b'b' | b'B') => Some(2),
                Some(b'o' | b'O') => Some(8),
                Some(b'x' | b'X') => Some(16),
                _ => None,
            }
        } else {
            None
        };
        if radix.is_some() {
            self.advance();
            self.advance();
        }
        let digits_start = self.pos;
        self.read_number_digits(radix.unwrap_or(10), start, line, col)?;
        if radix.is_some() && self.pos == digits_start {
            return Err(SparError::LexError {
                message: "expected a digit after numeric base prefix".to_string(),
                span: Span::new(start, self.pos, line, col),
            });
        }
        if radix.is_some()
            && self
                .peek()
                .is_some_and(|c| c.is_ascii_alphanumeric() && c != b'i' && c != b'u')
        {
            return Err(SparError::LexError {
                message: "invalid digit in numeric literal".to_string(),
                span: Span::new(start, self.pos + 1, line, col),
            });
        }

        // check for float: digit '.' digit
        if radix.is_none()
            && self.peek() == Some(b'.')
            && self.peek_at(1).is_some_and(|c| c.is_ascii_digit())
        {
            self.advance(); // .
            self.read_number_digits(10, start, line, col)?;
            let s: String = self.source[num_start..self.pos]
                .chars()
                .filter(|&c| c != '_')
                .collect();
            let value = s.parse::<f64>().map_err(|_| SparError::LexError {
                message: "invalid number literal".to_string(),
                span: Span::new(start, self.pos, line, col),
            })?;
            if self.peek() == Some(b'f') {
                let suffix = self.read_ident();
                return match suffix.as_str() {
                    "f32" => Ok(Token::FixedFloatLit(value as f32)),
                    "f64" => Ok(Token::FloatLit(value)),
                    _ => Err(SparError::LexError {
                        message: format!("unsupported numeric suffix `{suffix}`"),
                        span: Span::new(start, self.pos, line, col),
                    }),
                };
            }
            Ok(Token::FloatLit(value))
        } else {
            if radix.is_none() && self.peek() == Some(b'.') && self.peek_at(1) == Some(b'_') {
                return Err(SparError::LexError {
                    message: "numeric separator must be between digits".to_string(),
                    span: Span::new(start, self.pos + 2, line, col),
                });
            }
            let s: String = self.source[digits_start..self.pos]
                .chars()
                .filter(|&c| c != '_')
                .collect();
            let parse_u64 = || u64::from_str_radix(&s, radix.unwrap_or(10));
            if matches!(self.peek(), Some(b'i' | b'u' | b'f')) {
                let suffix = self.read_ident();
                return match suffix.as_str() {
                    "u64" => parse_u64()
                        .map(Token::UIntLit)
                        .map_err(|_| SparError::LexError {
                            message: "integer literal is out of range for u64".to_string(),
                            span: Span::new(start, self.pos, line, col),
                        }),
                    "i64" => match parse_u64() {
                        Ok(value) if value <= i64::MAX as u64 => Ok(Token::IntLit(value as i64)),
                        Ok(0x8000_0000_0000_0000) => Ok(Token::I64MinMagnitude),
                        _ => Err(SparError::LexError {
                            message: "integer literal is out of range for i64".to_string(),
                            span: Span::new(start, self.pos, line, col),
                        }),
                    },
                    "f32" if radix.is_none() => s
                        .parse::<f64>()
                        .map(|value| Token::FixedFloatLit(value as f32))
                        .map_err(|_| SparError::LexError {
                            message: "invalid f32 literal".to_string(),
                            span: Span::new(start, self.pos, line, col),
                        }),
                    "f64" if radix.is_none() => {
                        s.parse::<f64>()
                            .map(Token::FloatLit)
                            .map_err(|_| SparError::LexError {
                                message: "invalid f64 literal".to_string(),
                                span: Span::new(start, self.pos, line, col),
                            })
                    }
                    _ => {
                        let Some(kind) = crate::numeric::FixedKind::from_name(&suffix) else {
                            return Err(SparError::LexError {
                                message: format!("unsupported numeric suffix `{suffix}`"),
                                span: Span::new(start, self.pos, line, col),
                            });
                        };
                        parse_u64()
                            .ok()
                            .and_then(|value| i64::try_from(value).ok())
                            .map(|value| Token::FixedIntLit(kind, value))
                            .ok_or_else(|| SparError::LexError {
                                message: format!("integer literal is out of range for {suffix}"),
                                span: Span::new(start, self.pos, line, col),
                            })
                    }
                };
            }
            match parse_u64() {
                Ok(value) if value <= i64::MAX as u64 => Ok(Token::IntLit(value as i64)),
                Ok(value) => Ok(Token::UIntLit(value)),
                Err(_) => Err(SparError::LexError {
                    message: "integer literal is out of range for u64".to_string(),
                    span: Span::new(start, self.pos, line, col),
                }),
            }
        }
    }

    fn read_number_digits(
        &mut self,
        radix: u32,
        start: usize,
        line: u32,
        col: u32,
    ) -> Result<(), SparError> {
        let mut previous_was_digit = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_hexdigit() && (c as char).is_digit(radix) {
                self.advance();
                previous_was_digit = true;
            } else if c == b'_' {
                self.advance();
                if !previous_was_digit
                    || !self.peek().is_some_and(|next| {
                        next.is_ascii_hexdigit() && (next as char).is_digit(radix)
                    })
                {
                    return Err(SparError::LexError {
                        message: "numeric separator must be between digits".to_string(),
                        span: Span::new(start, self.pos, line, col),
                    });
                }
                previous_was_digit = false;
            } else {
                break;
            }
        }
        Ok(())
    }

    /// Called right after an `Ident("run")` token has been pushed. Scans
    /// ahead (without committing) for up to two bare-identifier header words
    /// (`[spar|bash] [os]`) followed by `{`. `run bash ... { }` keeps the raw
    /// text body (`RunStart`/`ShellFragment`/`RunEnd`); every other header
    /// opens a native shell body (`ShellBlockStart`). If no `{` follows the
    /// words, the position is left untouched and `run`/the tentative words
    /// lex as ordinary tokens on the next loop iterations — this keeps the
    /// check honest rather than assuming `run` always opens a block.
    fn maybe_enter_run_body(&mut self, tokens: &mut Vec<SpannedToken>) -> Result<(), SparError> {
        let is_space = |byte: Option<u8>| matches!(byte, Some(b' ' | b'\t' | b'\r' | b'\n'));
        let mut offset = 0usize;
        let mut words: Vec<(usize, usize)> = Vec::new(); // (start, end) relative to self.pos
        loop {
            while is_space(self.peek_at(offset)) {
                offset += 1;
            }
            let start = offset;
            while matches!(self.peek_at(offset), Some(b) if b.is_ascii_alphanumeric() || b == b'_')
            {
                offset += 1;
            }
            if offset == start || words.len() == 2 {
                offset = start;
                break;
            }
            words.push((start, offset));
        }
        while is_space(self.peek_at(offset)) {
            offset += 1;
        }
        if self.peek_at(offset) != Some(b'{') {
            return Ok(());
        }
        let is_bash = words
            .first()
            .is_some_and(|(start, end)| &self.source[self.pos + start..self.pos + end] == "bash");

        // Commit: emit each header word as an identifier.
        let mut consumed = 0usize;
        for (start, end) in &words {
            for _ in consumed..*start {
                self.advance();
            }
            let (word_pos, word_line, word_col) = (self.pos, self.line, self.col);
            let text = self.source[word_pos..word_pos + (end - start)].to_string();
            for _ in *start..*end {
                self.advance();
            }
            tokens.push(SpannedToken::new(
                Token::Ident(text),
                self.span_at(word_pos, word_line, word_col),
            ));
            consumed = *end;
        }
        for _ in consumed..offset {
            self.advance();
        }

        let (brace_pos, brace_line, brace_col) = (self.pos, self.line, self.col);
        self.advance(); // consume '{'
        let span = self.span_at(brace_pos, brace_line, brace_col);
        if is_bash {
            tokens.push(SpannedToken::new(Token::RunStart, span));
            self.lex_run_body(tokens)
        } else {
            tokens.push(SpannedToken::new(Token::ShellBlockStart, span));
            self.lex_shell_block(tokens, false)
        }
    }

    /// Lexes the raw shell body of a `run { ... }` block: everything up to
    /// the matching `}` is copied verbatim as `ShellFragment` text, except
    /// `${expr}` islands (tokenized exactly like string interpolation via
    /// `tokenize_interp`). A `#{` escape is kept verbatim in the shell
    /// fragment while preventing its brace group from becoming a Spar
    /// interpolation; `task_lowering` later turns it into literal `${` in
    /// executable shell text. Keeping the source spelling here lets the
    /// formatter round-trip it. Brace depth is tracked over every literal
    /// `{`/`}` byte (including escaped ones) so shell brace groups don't
    /// prematurely close the block.
    fn lex_run_body(&mut self, tokens: &mut Vec<SpannedToken>) -> Result<(), SparError> {
        let mut fragment = String::new();
        let mut frag_start = self.pos;
        let mut frag_line = self.line;
        let mut frag_col = self.col;
        let mut depth: u32 = 1;

        loop {
            match self.peek() {
                None => {
                    return Err(SparError::LexError {
                        message: "unterminated run block — expected '}'".to_string(),
                        span: Span::new(frag_start, self.pos, frag_line, frag_col),
                    });
                }
                Some(b'#') if self.peek_at(1) == Some(b'{') => {
                    self.advance(); // #
                    self.advance(); // {
                    fragment.push_str("#{");
                    depth += 1;
                }
                Some(b'$') if self.peek_at(1) == Some(b'{') => {
                    tokens.push(SpannedToken::new(
                        Token::ShellFragment(std::mem::take(&mut fragment)),
                        Span::new(frag_start, self.pos, frag_line, frag_col),
                    ));
                    self.advance(); // $
                    self.advance(); // {
                    let interp_span = Span::new(self.pos - 2, self.pos, self.line, self.col);
                    tokens.push(SpannedToken::new(Token::InterpolStart, interp_span));
                    let mut brace_depth: u32 = 1;
                    self.tokenize_interp(tokens, &mut brace_depth)?;
                    tokens.push(SpannedToken::new(
                        Token::InterpolEnd,
                        Span::new(self.pos, self.pos, self.line, self.col),
                    ));
                    frag_start = self.pos;
                    frag_line = self.line;
                    frag_col = self.col;
                }
                Some(b'{') => {
                    self.advance();
                    fragment.push('{');
                    depth += 1;
                }
                Some(b'}') => {
                    self.advance();
                    depth -= 1;
                    if depth == 0 {
                        tokens.push(SpannedToken::new(
                            Token::ShellFragment(std::mem::take(&mut fragment)),
                            Span::new(frag_start, self.pos - 1, frag_line, frag_col),
                        ));
                        tokens.push(SpannedToken::new(
                            Token::RunEnd,
                            self.span_at(self.pos - 1, self.line, self.col),
                        ));
                        return Ok(());
                    }
                    fragment.push('}');
                }
                Some(_) => {
                    if let Some(ch) = self.advance_char() {
                        fragment.push(ch);
                    }
                }
            }
        }
    }

    /// Replaces a just-emitted `TypeShell` with `ShellBlockStart` when the
    /// keyword is followed by `{`, then lexes the body with the native command
    /// tokenizer. A plain `shell` type annotation is left untouched.
    fn maybe_enter_shell_body(&mut self, tokens: &mut Vec<SpannedToken>) -> Result<(), SparError> {
        let mut offset = 0usize;
        while matches!(
            self.peek_at(offset),
            Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n')
        ) {
            offset += 1;
        }
        let mut brace_offset = offset;
        let foreign_bash = self.source[self.pos + offset..].starts_with("bash")
            && !self
                .peek_at(offset + 4)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        if foreign_bash {
            brace_offset += 4;
            while matches!(
                self.peek_at(brace_offset),
                Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n')
            ) {
                brace_offset += 1;
            }
        }
        if self.peek_at(brace_offset) != Some(b'{') {
            return Ok(());
        }

        for _ in 0..=brace_offset {
            self.advance();
        }
        let shell = tokens
            .pop()
            .expect("shell mode is entered immediately after emitting TypeShell");
        tokens.push(SpannedToken::new(
            if foreign_bash {
                Token::ShellForeignBlockStart("bash".into())
            } else {
                Token::ShellBlockStart
            },
            Span::new(shell.span.start, self.pos, shell.span.line, shell.span.col),
        ));
        if foreign_bash {
            self.lex_foreign_bash_block(tokens)
        } else {
            self.lex_shell_block(tokens, false)
        }
    }

    fn maybe_enter_exec_body(&mut self, tokens: &mut Vec<SpannedToken>) -> Result<(), SparError> {
        let mut offset = 0usize;
        while matches!(
            self.peek_at(offset),
            Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n')
        ) {
            offset += 1;
        }
        if self.peek_at(offset) != Some(b'{') {
            return Ok(());
        }
        for _ in 0..=offset {
            self.advance();
        }
        let exec = tokens
            .last()
            .expect("exec token was emitted before block lookahead");
        tokens.push(SpannedToken::new(
            Token::ShellBlockStart,
            Span::new(exec.span.start, self.pos, exec.span.line, exec.span.col),
        ));
        self.lex_shell_block(tokens, false)
    }

    fn lex_foreign_bash_block(&mut self, tokens: &mut Vec<SpannedToken>) -> Result<(), SparError> {
        let body_start = self.pos;
        let body_line = self.line;
        let body_col = self.col;
        let mut depth = 1_u32;
        let mut quote = None;
        let mut escaped = false;
        while let Some(byte) = self.peek() {
            if escaped {
                escaped = false;
                self.advance_char();
                continue;
            }
            if byte == b'\\' {
                escaped = true;
                self.advance();
                continue;
            }
            if matches!(byte, b'\'' | b'"') {
                quote = if quote == Some(byte) {
                    None
                } else if quote.is_none() {
                    Some(byte)
                } else {
                    quote
                };
                self.advance();
                continue;
            }
            if quote.is_none() {
                if byte == b'{' {
                    depth += 1;
                } else if byte == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        let body_end = self.pos;
                        let close_line = self.line;
                        let close_col = self.col;
                        self.advance();
                        let span = Span::new(body_start, body_end, body_line, body_col);
                        tokens.push(SpannedToken::new(
                            Token::ShellWord("bash".into()),
                            span.clone(),
                        ));
                        tokens.push(SpannedToken::new(
                            Token::ShellWord("-c".into()),
                            span.clone(),
                        ));
                        tokens.push(SpannedToken::new(
                            Token::ShellLiteralWord(self.source[body_start..body_end].to_string()),
                            span,
                        ));
                        tokens.push(SpannedToken::new(
                            Token::Semicolon,
                            Span::new(body_end, body_end, close_line, close_col),
                        ));
                        tokens.push(SpannedToken::new(
                            Token::ShellBlockEnd,
                            Span::new(body_end, self.pos, close_line, close_col),
                        ));
                        return Ok(());
                    }
                }
            }
            self.advance_char();
        }
        Err(SparError::LexError {
            message: "unterminated foreign Bash block — expected '}'".into(),
            span: Span::new(body_start, self.pos, body_line, body_col),
        })
    }

    fn lex_shell_block(
        &mut self,
        tokens: &mut Vec<SpannedToken>,
        function_body: bool,
    ) -> Result<(), SparError> {
        let body_start = self.pos;
        let body_line = self.line;
        let body_col = self.col;
        let mut depth = 1_u32;
        let mut quote = None;
        let mut escaped = false;

        while let Some(byte) = self.peek() {
            if escaped {
                escaped = false;
                self.advance_char();
                continue;
            }
            if byte == b'\\' && quote.is_some() {
                escaped = true;
                self.advance();
                continue;
            }
            if matches!(byte, b'\'' | b'"') {
                if quote == Some(byte) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(byte);
                }
                self.advance();
                continue;
            }
            if quote.is_none() {
                if byte == b'{' {
                    depth += 1;
                } else if byte == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        let body_end = self.pos;
                        let close_line = self.line;
                        let close_col = self.col;
                        self.advance();
                        let original = &self.source[body_start..body_end];
                        let (normalized, inserted_prefixes) =
                            normalize_shell_body_tracked(original, function_body);
                        let (nested, nested_comments) =
                            match Lexer::new(&normalized).tokenize_with_comments() {
                                Ok(lexed) => lexed,
                                Err(error) => {
                                    // The error's span is relative to the
                                    // normalized text; put it back on the
                                    // real source line.
                                    let offsets = NormalizedOffsets::new(
                                        original,
                                        &normalized,
                                        &inserted_prefixes,
                                    );
                                    return Err(remap_nested_lex_error(
                                        error, &offsets, original, body_start, body_line, body_col,
                                    ));
                                }
                            };
                        // Normalization inserts `~ ` prefixes and
                        // terminators and re-flows whitespace, so nested
                        // spans are relative to text that does not exist in
                        // the file. Map them back onto the original body.
                        let inserted: Vec<(usize, usize)> = nested
                            .iter()
                            .filter(|token| token.token == Token::ShellMarker)
                            .map(|token| (token.span.start, token.span.end))
                            .collect();
                        let offsets = NormalizedOffsets::new(original, &normalized, &inserted);
                        for mut token in nested.into_iter().filter(|token| {
                            token.token != Token::Eof
                                && (function_body || token.token != Token::ShellMarker)
                        }) {
                            let (start, end) =
                                offsets.original_range(original, token.span.start, token.span.end);
                            let (line, col) =
                                offsets.line_col(original, start, body_line, body_col);
                            token.span = Span::new(body_start + start, body_start + end, line, col);
                            tokens.push(token);
                        }
                        // Comments inside the block belong to the file too;
                        // dropping them would make the formatter delete them.
                        for comment in nested_comments {
                            let (start, _) = offsets.original_range(
                                original,
                                comment.start,
                                comment.start + comment.text.len(),
                            );
                            let (line, _) = offsets.line_col(original, start, body_line, body_col);
                            self.comments.push(CommentTrivia {
                                text: comment.text,
                                line,
                                is_trailing: comment.is_trailing,
                                start: body_start + start,
                            });
                        }
                        tokens.push(SpannedToken::new(
                            if function_body {
                                Token::RBrace
                            } else {
                                Token::ShellBlockEnd
                            },
                            Span::new(body_end, self.pos, close_line, close_col),
                        ));
                        return Ok(());
                    }
                }
            }
            self.advance_char();
        }

        let message = match quote {
            Some(byte) => format!("unterminated quote — expected a closing {}", byte as char),
            None => "unterminated shell block — expected '}' (unbalanced brace)".to_string(),
        };
        Err(SparError::LexError {
            message,
            span: Span::new(body_start, self.pos, body_line, body_col),
        })
    }

    fn should_enter_command_body(&self) -> bool {
        let mut offset = 0usize;
        while matches!(
            self.peek_at(offset),
            Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n')
        ) {
            offset += 1;
        }

        // Native `command` sugar is whitespace-delimited (`command echo ...`).
        // With no separation, `command` is an ordinary Spar identifier used
        // in an expression such as `command/2` or `command.foo`.
        if offset == 0 {
            return false;
        }
        let Some(next) = self.peek_at(offset) else {
            return false;
        };
        // `command` is a soft keyword. These tokens unambiguously continue a
        // normal Spar identifier/reference/call rather than introducing the
        // native command expression sugar.
        if matches!(
            next,
            b';' | b':'
                | b'?'
                | b'='
                | b','
                | b')'
                | b']'
                | b'}'
                | b'('
                | b'+'
                | b'*'
                | b'<'
                | b'>'
                | b'!'
        ) {
            return false;
        }
        if next == b'.' {
            let rest = &self.source[self.pos + offset..];
            // `./script`, `../script`, and the POSIX `. file` builtin.
            return rest.starts_with("./")
                || rest.starts_with("../")
                || rest
                    .get(1..)
                    .is_some_and(|after| after.starts_with(char::is_whitespace));
        }
        if next == b'-' {
            // A bare `command - ...` is not a valid native program name and
            // is overwhelmingly a Spar operator use.
            return false;
        }
        if next == b'/'
            && self
                .peek_at(offset + 1)
                .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            return false;
        }
        true
    }

    fn lex_command_body(&mut self, tokens: &mut Vec<SpannedToken>) -> Result<(), SparError> {
        let mut structured_mode = false;
        loop {
            let start = self.pos;
            let line = self.line;
            let col = self.col;

            match self.peek() {
                None | Some(b'\n') => {
                    return Err(SparError::LexError {
                        message: "unterminated command expression — expected ';'".to_string(),
                        span: Span::new(start, self.pos, line, col),
                    });
                }
                Some(b' ') | Some(b'\t') | Some(b'\r') => {
                    self.advance();
                }
                Some(b';') => {
                    self.advance();
                    tokens.push(SpannedToken::new(
                        Token::Semicolon,
                        self.span_at(start, line, col),
                    ));
                    return Ok(());
                }
                Some(b'{') | Some(b'}') => {
                    self.advance();
                    return Err(SparError::LexError {
                        message: "bare brace is not supported inside a shell command".to_string(),
                        span: self.span_at(start, line, col),
                    });
                }
                Some(b'|') => {
                    self.advance();
                    if self.peek() == Some(b'>') {
                        self.advance();
                        return Err(SparError::LexError {
                            message: "`|>` was removed from shell pipelines; use `|`".into(),
                            span: self.span_at(start, line, col),
                        });
                    } else if self.peek() == Some(b'|') {
                        self.advance();
                        structured_mode = false;
                        tokens.push(SpannedToken::new(
                            Token::OrOr,
                            self.span_at(start, line, col),
                        ));
                    } else {
                        tokens.push(SpannedToken::new(
                            Token::ShellPipe,
                            self.span_at(start, line, col),
                        ));
                        if structured_mode {
                            self.lex_shell_structured_stage(tokens)?;
                            if matches!(tokens.last().map(|token| &token.token),
                                Some(Token::ShellStructuredStage(raw)) if raw.starts_with("to ") || raw.starts_with("to\t"))
                            {
                                structured_mode = false;
                            }
                        } else {
                            self.maybe_lex_shell_decoder_stage(tokens)?;
                            structured_mode = matches!(
                                tokens.last().map(|token| &token.token),
                                Some(Token::ShellDecoderStage(_))
                            );
                        }
                    }
                }
                Some(byte) if byte.is_ascii_digit() => {
                    let mut offset = 0usize;
                    while self.peek_at(offset).is_some_and(|b| b.is_ascii_digit()) {
                        offset += 1;
                    }
                    if self.peek_at(offset) != Some(b'>') {
                        self.lex_bare_shell_word(tokens, start, line, col);
                        continue;
                    }
                    let fd = self.source[start..start + offset]
                        .parse::<u32>()
                        .map_err(|_| SparError::LexError {
                            message: "file descriptor is too large".into(),
                            span: Span::new(start, start + offset, line, col),
                        })?;
                    for _ in 0..=offset {
                        self.advance();
                    }
                    let token = if self.peek() == Some(b'&') {
                        self.advance();
                        let target_start = self.pos;
                        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                            self.advance();
                        }
                        if target_start == self.pos {
                            return Err(SparError::LexError {
                                message: "expected target fd after '>&'".into(),
                                span: self.span_at(start, line, col),
                            });
                        }
                        let target =
                            self.source[target_start..self.pos]
                                .parse::<u32>()
                                .map_err(|_| SparError::LexError {
                                    message: "file descriptor is too large".into(),
                                    span: self.span_at(start, line, col),
                                })?;
                        Token::ShellFdDuplicate { fd, target }
                    } else {
                        let append = if self.peek() == Some(b'>') {
                            self.advance();
                            true
                        } else {
                            false
                        };
                        if fd == 2 && !append {
                            Token::ShellRedirectStderr
                        } else {
                            Token::ShellFdRedirect { fd, append }
                        }
                    };
                    tokens.push(SpannedToken::new(token, self.span_at(start, line, col)));
                }
                Some(b'&') => {
                    self.advance();
                    let token = if self.peek() == Some(b'&') {
                        self.advance();
                        structured_mode = false;
                        Token::AndAnd
                    } else if self.peek() == Some(b'>') {
                        self.advance();
                        let append = if self.peek() == Some(b'>') {
                            self.advance();
                            true
                        } else {
                            false
                        };
                        Token::ShellRedirectBoth { append }
                    } else {
                        structured_mode = false;
                        Token::ShellBackground
                    };
                    tokens.push(SpannedToken::new(token, self.span_at(start, line, col)));
                }
                Some(b'<') => {
                    self.advance();
                    tokens.push(SpannedToken::new(Token::Lt, self.span_at(start, line, col)));
                }
                Some(b'>') => {
                    self.advance();
                    let token = if self.peek() == Some(b'>') {
                        self.advance();
                        Token::ShellRedirectAppend
                    } else {
                        Token::Gt
                    };
                    tokens.push(SpannedToken::new(token, self.span_at(start, line, col)));
                }
                Some(b'"') => self.lex_quoted_shell_word(tokens, start, line, col)?,
                Some(b'\'') => self.lex_literal_shell_word(tokens, start, line, col)?,
                Some(_) => self.lex_bare_shell_word(tokens, start, line, col),
            }
        }
    }

    /// If a native byte pipe is immediately followed by the standalone
    /// `from` bridge, preserve the complete decoder specification as raw text.
    /// This keeps quotes and nested Spar expressions intact for `shell_lang`.
    fn maybe_lex_shell_decoder_stage(
        &mut self,
        tokens: &mut Vec<SpannedToken>,
    ) -> Result<(), SparError> {
        let mut offset = 0usize;
        while matches!(self.peek_at(offset), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            offset += 1;
        }
        let word = self.pos + offset;
        let rest = &self.source[word..];
        if !rest.starts_with("from") {
            return Ok(());
        }
        let after = rest.as_bytes().get(4).copied();
        if !matches!(after, Some(b' ' | b'\t' | b'\r' | b'\n')) {
            return Ok(());
        }

        for _ in 0..offset + 4 {
            self.advance_char();
        }
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.advance_char();
        }

        let start = self.pos;
        let line = self.line;
        let col = self.col;
        let mut quote = None;
        let mut escaped = false;
        let mut paren = 0_u32;
        let mut bracket = 0_u32;
        let mut brace = 0_u32;

        while let Some(byte) = self.peek() {
            if escaped {
                escaped = false;
                self.advance_char();
                continue;
            }
            if byte == b'\\' && quote != Some(b'\'') {
                escaped = true;
                self.advance();
                continue;
            }
            if matches!(byte, b'\'' | b'"') {
                quote = if quote == Some(byte) {
                    None
                } else if quote.is_none() {
                    Some(byte)
                } else {
                    quote
                };
                self.advance();
                continue;
            }
            if quote.is_none() {
                match byte {
                    b'(' => paren += 1,
                    b')' => paren = paren.saturating_sub(1),
                    b'[' => bracket += 1,
                    b']' => bracket = bracket.saturating_sub(1),
                    b'{' => brace += 1,
                    b'}' => brace = brace.saturating_sub(1),
                    b';' | b'|' | b'&' if paren == 0 && bracket == 0 && brace == 0 => break,
                    _ => {}
                }
            }
            self.advance_char();
        }

        let end = self.pos;
        let raw = self.source[start..end].trim_end();
        if raw.is_empty() {
            return Err(SparError::LexError {
                message: "`from` expects a decoder name".into(),
                span: Span::new(start, end.max(start + 1), line, col),
            });
        }
        let trimmed_end = start + raw.len();
        tokens.push(SpannedToken::new(
            Token::ShellDecoderStage(raw.to_string()),
            Span::new(start, trimmed_end, line, col),
        ));
        Ok(())
    }

    /// Captures one ordinary Spar expression after `| from FORMAT |` or a
    /// subsequent typed shell stage.
    ///
    /// The outer native-command lexer cannot tokenize a closure/call/list as
    /// shell argv without losing Spar syntax. Instead it preserves the stage
    /// source verbatim until the next top-level shell/structured pipe or the
    /// command terminator. `shell_lang` feeds this text back through the
    /// ordinary Spar lexer/parser.
    fn lex_shell_structured_stage(
        &mut self,
        tokens: &mut Vec<SpannedToken>,
    ) -> Result<(), SparError> {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.advance_char();
        }
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        let mut quote = None;
        let mut escaped = false;
        let mut paren = 0_u32;
        let mut bracket = 0_u32;
        let mut brace = 0_u32;
        let starts_with_closure = self.peek() == Some(b'|');
        let mut closure_pipes = 0_u8;
        // `to FORMAT > file` ends the stage at the redirect, which the shell
        // lexer then reads as an ordinary output redirection.
        let is_encoder_stage = {
            let rest = &self.source[start..];
            rest.starts_with("to") && rest[2..].starts_with([' ', '\t'])
        };

        while let Some(byte) = self.peek() {
            if escaped {
                escaped = false;
                self.advance_char();
                continue;
            }
            if byte == b'\\' && quote != Some(b'\'') {
                escaped = true;
                self.advance();
                continue;
            }
            if matches!(byte, b'\'' | b'"') {
                quote = if quote == Some(byte) {
                    None
                } else if quote.is_none() {
                    Some(byte)
                } else {
                    quote
                };
                self.advance();
                continue;
            }
            if quote.is_none() {
                match byte {
                    b'>' if is_encoder_stage && paren == 0 && bracket == 0 && brace == 0 => break,
                    b'(' => paren += 1,
                    b')' => paren = paren.saturating_sub(1),
                    b'[' => bracket += 1,
                    b']' => bracket = bracket.saturating_sub(1),
                    b'{' => brace += 1,
                    b'}' => brace = brace.saturating_sub(1),
                    b';' if paren == 0 && bracket == 0 && brace == 0 => break,
                    b'|' if paren == 0 && bracket == 0 && brace == 0 => {
                        if starts_with_closure && closure_pipes < 2 {
                            closure_pipes += 1;
                            self.advance();
                            continue;
                        }
                        if starts_with_closure && self.peek_at(1) == Some(b'|') {
                            self.advance();
                            self.advance();
                            continue;
                        }
                        break;
                    }
                    b'&' if paren == 0
                        && bracket == 0
                        && brace == 0
                        && self.peek_at(1) == Some(b'&')
                        && !(starts_with_closure && closure_pipes == 2) =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
            self.advance_char();
        }

        let end = self.pos;
        let raw = self.source[start..end].trim_end();
        if raw.is_empty() {
            return Err(SparError::LexError {
                message: "expected a Spar stage after '|'".into(),
                span: Span::new(start, end.max(start + 1), line, col),
            });
        }
        let trimmed_end = start + raw.len();
        tokens.push(SpannedToken::new(
            Token::ShellStructuredStage(raw.to_string()),
            Span::new(start, trimmed_end, line, col),
        ));
        Ok(())
    }

    fn lex_quoted_shell_word(
        &mut self,
        tokens: &mut Vec<SpannedToken>,
        start: usize,
        line: u32,
        col: u32,
    ) -> Result<(), SparError> {
        self.advance();
        let mut word = String::new();
        loop {
            match self.peek() {
                None | Some(b'\n') => {
                    return Err(SparError::LexError {
                        message: "unterminated quoted shell word".to_string(),
                        span: self.span_at(start, line, col),
                    });
                }
                Some(b'"') => {
                    self.advance();
                    tokens.push(SpannedToken::new(
                        Token::ShellWord(word),
                        self.span_at(start, line, col),
                    ));
                    return Ok(());
                }
                Some(b'\\') if matches!(self.peek_at(1), Some(b'\\') | Some(b'"')) => {
                    self.advance();
                    word.push(self.advance().expect("escaped byte was peeked") as char);
                }
                Some(_) => {
                    if let Some(ch) = self.advance_char() {
                        word.push(ch);
                    }
                }
            }
        }
    }

    fn lex_literal_shell_word(
        &mut self,
        tokens: &mut Vec<SpannedToken>,
        start: usize,
        line: u32,
        col: u32,
    ) -> Result<(), SparError> {
        self.advance();
        let content_start = self.pos;
        while let Some(byte) = self.peek() {
            if byte == b'\'' {
                let text = self.source[content_start..self.pos].to_string();
                self.advance();
                tokens.push(SpannedToken::new(
                    Token::ShellLiteralWord(text),
                    self.span_at(start, line, col),
                ));
                return Ok(());
            }
            self.advance_char();
        }
        Err(SparError::LexError {
            message: "unterminated single-quoted shell word".into(),
            span: self.span_at(start, line, col),
        })
    }

    fn lex_bare_shell_word(
        &mut self,
        tokens: &mut Vec<SpannedToken>,
        start: usize,
        line: u32,
        col: u32,
    ) {
        while let Some(byte) = self.peek() {
            if byte == b'$' && self.peek_at(1) == Some(b'{') {
                self.advance();
                self.advance();
                let mut depth = 1_u32;
                while let Some(interpolation_byte) = self.peek() {
                    self.advance_char();
                    if interpolation_byte == b'{' {
                        depth += 1;
                    } else if interpolation_byte == b'}' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
                continue;
            }
            // An escaped delimiter belongs to this argv word, including escaped
            // whitespace and punctuation. Decode the backslash after tokenization.
            if byte == b'\\' && self.peek_at(1).is_some_and(|next| next != b'\n') {
                self.advance();
                self.advance_char();
                continue;
            }
            // `$(...)` is one shell-word segment even when the native command
            // contains spaces, pipes, redirects, or logical operators.  Keep
            // it inside this ShellWord token; shell_lang later parses the
            // captured segment structurally and appends its text result to
            // the surrounding argv word without Bash-style splitting.
            if byte == b'$' && self.peek_at(1) == Some(b'(') {
                self.consume_shell_word_command_substitution();
                continue;
            }
            if byte.is_ascii_whitespace()
                || matches!(
                    byte,
                    b';' | b'|' | b'&' | b'<' | b'>' | b'{' | b'}' | b'"' | b'\''
                )
            {
                break;
            }
            self.advance_char();
        }
        tokens.push(SpannedToken::new(
            Token::ShellWord(self.source[start..self.pos].to_string()),
            self.span_at(start, line, col),
        ));
    }

    fn consume_shell_word_command_substitution(&mut self) {
        debug_assert_eq!(self.peek(), Some(b'$'));
        debug_assert_eq!(self.peek_at(1), Some(b'('));
        self.advance();
        self.advance();
        let mut depth = 1_u32;
        let mut quote = None;
        let mut escaped = false;
        while let Some(byte) = self.peek() {
            if escaped {
                escaped = false;
                self.advance_char();
                continue;
            }
            if byte == b'\\' && quote != Some(b'\'') {
                escaped = true;
                self.advance();
                continue;
            }
            if matches!(byte, b'\'' | b'"') {
                quote = if quote == Some(byte) {
                    None
                } else if quote.is_none() {
                    Some(byte)
                } else {
                    quote
                };
                self.advance();
                continue;
            }
            if quote.is_none() {
                if byte == b'(' {
                    depth += 1;
                } else if byte == b')' {
                    depth -= 1;
                    self.advance();
                    if depth == 0 {
                        return;
                    }
                    continue;
                }
            }
            self.advance_char();
        }
    }

    pub fn tokenize(mut self) -> Result<Vec<SpannedToken>, SparError> {
        self.tokenize_inner()
    }

    pub fn tokenize_with_comments(
        mut self,
    ) -> Result<(Vec<SpannedToken>, Vec<CommentTrivia>), SparError> {
        let tokens = self.tokenize_inner()?;
        Ok((tokens, self.comments))
    }

    fn tokenize_inner(&mut self) -> Result<Vec<SpannedToken>, SparError> {
        let mut tokens: Vec<SpannedToken> = Vec::new();

        if self.shebang.is_some() {
            self.skip_line_comment(); // stops before the '\n', same as `//`
        }

        loop {
            let start = self.pos;
            let line = self.line;
            let col = self.col;

            let c = match self.peek() {
                None => break,
                Some(c) => c,
            };

            match c {
                b' ' | b'\t' | b'\r' | b'\n' => {
                    self.advance();
                }
                b'"' => {
                    self.advance();
                    self.lex_string(&mut tokens, start, line, col)?;
                    self.last_token_line = line;
                }
                b'$' if self.peek_at(1) == Some(b'(') => {
                    self.advance();
                    self.advance();
                    tokens.push(SpannedToken::new(
                        Token::CommandSubStart,
                        self.span_at(start, line, col),
                    ));
                    self.lex_command_substitution(&mut tokens, start, line, col)?;
                    self.last_token_line = line;
                }
                b'{' => {
                    let shell_result_body = is_shell_result_function_header(&tokens);
                    self.advance();
                    tokens.push(SpannedToken::new(
                        Token::LBrace,
                        self.span_at(start, line, col),
                    ));
                    self.last_token_line = line;
                    if shell_result_body {
                        self.lex_shell_block(&mut tokens, true)?;
                    }
                }
                b'}' => {
                    self.advance();
                    tokens.push(SpannedToken::new(
                        Token::RBrace,
                        self.span_at(start, line, col),
                    ));
                    self.last_token_line = line;
                }
                _ => {
                    let marker_ok = matches!(
                        tokens.last().map(|token| &token.token),
                        None | Some(
                            Token::Semicolon | Token::LBrace | Token::RBrace | Token::ShellBlockEnd
                        )
                    );
                    if let Some(t) = self.lex_single_token(c, start, line, col, marker_ok)? {
                        self.last_token_line = line;
                        let is_run = matches!(&t.token, Token::Ident(s) if s == "run");
                        let is_shell_return_type =
                            matches!(tokens.last().map(|token| &token.token), Some(Token::Arrow));
                        let is_shell =
                            matches!(&t.token, Token::TypeShell) && !is_shell_return_type;
                        let is_command = matches!(&t.token, Token::ShellMarker);
                        let is_exec = matches!(&t.token, Token::KwExec);
                        tokens.push(t);
                        if is_run {
                            self.maybe_enter_run_body(&mut tokens)?;
                        } else if is_shell {
                            self.maybe_enter_shell_body(&mut tokens)?;
                        } else if is_command && self.should_enter_command_body() {
                            self.lex_command_body(&mut tokens)?;
                        } else if is_exec {
                            self.maybe_enter_exec_body(&mut tokens)?;
                        }
                    }
                }
            }
        }

        tokens.push(SpannedToken::new(
            Token::Eof,
            Span::new(self.pos, self.pos, self.line, self.col),
        ));

        Ok(tokens)
    }

    fn lex_command_substitution(
        &mut self,
        tokens: &mut Vec<SpannedToken>,
        expression_start: usize,
        expression_line: u32,
        expression_col: u32,
    ) -> Result<(), SparError> {
        let body_start = self.pos;
        let mut quote = None;
        let mut escaped = false;
        let mut depth = 1_u32;
        while let Some(byte) = self.peek() {
            if escaped {
                escaped = false;
                self.advance_char();
                continue;
            }
            if byte == b'\\' && quote.is_some() {
                escaped = true;
                self.advance();
                continue;
            }
            if matches!(byte, b'\'' | b'"') {
                quote = if quote == Some(byte) {
                    None
                } else if quote.is_none() {
                    Some(byte)
                } else {
                    quote
                };
                self.advance();
                continue;
            }
            if quote.is_none() {
                if byte == b'(' {
                    depth += 1;
                } else if byte == b')' {
                    depth -= 1;
                    if depth == 0 {
                        let body_end = self.pos;
                        self.advance();
                        let original = &self.source[body_start..body_end];
                        let mut normalized_body = String::new();
                        for line in original.trim().lines() {
                            append_native_command_line(&mut normalized_body, line);
                        }
                        let normalized_body = normalized_body.trim();
                        let wrapped = format!("~ {normalized_body};");
                        let nested =
                            Lexer::new(&wrapped)
                                .tokenize()
                                .map_err(|error| match error {
                                    // Spans in `wrapped` mean nothing in the file;
                                    // point at the substitution instead.
                                    SparError::LexError { message, .. } => SparError::LexError {
                                        message,
                                        span: Span::new(
                                            expression_start,
                                            self.pos,
                                            expression_line,
                                            expression_col,
                                        ),
                                    },
                                    other => other,
                                })?;
                        // `wrapped` inserts a `~ ` prefix and a `;` terminator and
                        // re-flows whitespace, so nested spans do not exist in the file.
                        // Map them back onto the original body like the `shell { }` path.
                        let inserted: Vec<(usize, usize)> = nested
                            .iter()
                            .filter(|token| token.token == Token::ShellMarker)
                            .map(|token| (token.span.start, token.span.end))
                            .collect();
                        let offsets = NormalizedOffsets::new(original, &wrapped, &inserted);
                        let mut mapped: Vec<SpannedToken> = nested
                            .into_iter()
                            .filter(|token| {
                                token.token != Token::ShellMarker && token.token != Token::Eof
                            })
                            .map(|mut token| {
                                let (start, end) = offsets.original_range(
                                    original,
                                    token.span.start,
                                    token.span.end,
                                );
                                let (line, col) = offsets.line_col(
                                    original,
                                    start,
                                    expression_line,
                                    expression_col + 2,
                                );
                                token.span =
                                    Span::new(body_start + start, body_start + end, line, col);
                                token
                            })
                            .collect();
                        if mapped
                            .last()
                            .is_some_and(|token| token.token == Token::Semicolon)
                        {
                            mapped.pop();
                        }
                        tokens.extend(mapped);
                        tokens.push(SpannedToken::new(
                            Token::CommandSubEnd,
                            Span::new(body_end, self.pos, self.line, self.col),
                        ));
                        return Ok(());
                    }
                }
            }
            self.advance_char();
        }
        Err(SparError::LexError {
            message: "unterminated command substitution — expected ')'".into(),
            span: Span::new(expression_start, self.pos, expression_line, expression_col),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::Token;

    fn lex(src: &str) -> Vec<Token> {
        Lexer::new(src)
            .tokenize()
            .expect("lex failed")
            .into_iter()
            .map(|st| st.token)
            .collect()
    }

    #[test]
    fn command_substitution_words_keep_their_own_spans() {
        let src = "var d: string = $(ffprobe -v error \"${input}\");\n";
        let tokens = Lexer::new(src).tokenize().expect("lex failed");
        let words: Vec<(String, usize, usize)> = tokens
            .iter()
            .filter_map(|t| match &t.token {
                Token::ShellWord(word) => Some((word.clone(), t.span.start, t.span.end)),
                _ => None,
            })
            .collect();
        assert_eq!(
            words[0],
            (
                "ffprobe".to_string(),
                src.find("ffprobe").unwrap(),
                src.find("ffprobe").unwrap() + 7
            )
        );
        assert_eq!(
            words[1],
            (
                "-v".to_string(),
                src.find("-v").unwrap(),
                src.find("-v").unwrap() + 2
            )
        );
        assert_eq!(
            words[2],
            (
                "error".to_string(),
                src.find("error").unwrap(),
                src.find("error").unwrap() + 5
            )
        );
        // The quoted interpolation word sits after `error` and inside the parens.
        let (_, start, end) = &words[3];
        assert!(
            *start >= src.find("\"${input}\"").unwrap()
                && *end <= src.find("\"${input}\"").unwrap() + 10,
            "quoted word span was {start}..{end}"
        );
        // No word may span the whole substitution body any more.
        assert!(words.iter().all(|(_, s, e)| !(*s == 15 && *e == 42)));
    }

    #[test]
    fn multibyte_utf8_in_string_literal_decodes_correctly() {
        // Regression: the string-fragment scanner used to cast raw u8
        // bytes to char one at a time, which mis-decodes any multi-byte
        // UTF-8 sequence (an em-dash, an accented letter, ...) into
        // several garbage Latin-1-ish characters instead of the one real
        // character.
        let tokens = lex(r#""café — naïve""#);
        assert_eq!(tokens[1], Token::StringFragment("café — naïve".into()));
    }

    #[test]
    fn multibyte_utf8_in_run_block_decodes_correctly() {
        let tokens = lex("task X { run bash { echo café; }; }");
        assert!(
            tokens
                .iter()
                .any(|t| matches!(t, Token::ShellFragment(s) if s.contains("café"))),
            "expected a ShellFragment containing 'café', got: {tokens:?}"
        );
    }

    #[test]
    fn test_basic_var_decl() {
        assert_eq!(
            lex("var port: int = 3000;"),
            vec![
                Token::Var,
                Token::Ident("port".into()),
                Token::Colon,
                Token::TypeInt,
                Token::Eq,
                Token::IntLit(3000),
                Token::Semicolon,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_export_var() {
        let tokens = lex(r#"export var version: string = "1.0.0";"#);
        assert_eq!(tokens[0], Token::Export);
        assert_eq!(tokens[1], Token::Var);
        assert_eq!(tokens[2], Token::Ident("version".into()));
        assert_eq!(tokens[3], Token::Colon);
        assert_eq!(tokens[4], Token::TypeStr);
        assert_eq!(tokens[5], Token::Eq);
        assert_eq!(tokens[6], Token::StringStart);
    }

    #[test]
    fn test_plain_string() {
        assert_eq!(
            lex(r#""base.cl""#),
            vec![
                Token::StringStart,
                Token::StringFragment("base.cl".into()),
                Token::StringEnd,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_interp_single() {
        assert_eq!(
            lex(r#""http://${host}""#),
            vec![
                Token::StringStart,
                Token::StringFragment("http://".into()),
                Token::InterpolStart,
                Token::Ident("host".into()),
                Token::InterpolEnd,
                Token::StringFragment("".into()),
                Token::StringEnd,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_interp_multiple() {
        assert_eq!(
            lex(r#""${host}:${port}""#),
            vec![
                Token::StringStart,
                Token::StringFragment("".into()),
                Token::InterpolStart,
                Token::Ident("host".into()),
                Token::InterpolEnd,
                Token::StringFragment(":".into()),
                Token::InterpolStart,
                Token::Ident("port".into()),
                Token::InterpolEnd,
                Token::StringFragment("".into()),
                Token::StringEnd,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_import_with_alias() {
        assert_eq!(
            lex(r#"import "base.cl" as config;"#),
            vec![
                Token::Import,
                Token::StringStart,
                Token::StringFragment("base.cl".into()),
                Token::StringEnd,
                Token::As,
                Token::Ident("config".into()),
                Token::Semicolon,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_section_decl() {
        assert_eq!(
            lex("[server]{"),
            vec![
                Token::LBracket,
                Token::Ident("server".into()),
                Token::RBracket,
                Token::LBrace,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_multi_char_ops() {
        assert_eq!(
            lex("?? :: ..."),
            vec![
                Token::QuestionQuestion,
                Token::ColonColon,
                Token::DotDotDot,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_namespace_ref() {
        assert_eq!(
            lex("global::port"),
            vec![
                Token::Ident("global".into()),
                Token::ColonColon,
                Token::Ident("port".into()),
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_float_literal() {
        #[allow(clippy::approx_constant)]
        {
            assert_eq!(lex("3.14"), vec![Token::FloatLit(3.14), Token::Eof]);
        }
    }

    #[test]
    fn test_int_not_float() {
        assert_eq!(lex("3000"), vec![Token::IntLit(3000), Token::Eof]);
    }

    #[test]
    fn test_dynamic_decl() {
        let tokens = lex(r#"dynamic var tags = [2026, "prod", true];"#);
        assert_eq!(tokens[0], Token::Dynamic);
        assert_eq!(tokens[1], Token::Var);
        assert_eq!(tokens[2], Token::Ident("tags".into()));
    }

    #[test]
    fn test_bool_keywords() {
        assert_eq!(
            lex("true false"),
            vec![Token::True, Token::False, Token::Eof]
        );
    }

    #[test]
    fn test_all_keywords() {
        assert_eq!(
            lex("var export import as dynamic string int float bool true false section"),
            vec![
                Token::Var,
                Token::Export,
                Token::Import,
                Token::As,
                Token::Dynamic,
                Token::TypeStr,
                Token::TypeInt,
                Token::TypeFloat,
                Token::TypeBool,
                Token::True,
                Token::False,
                Token::TypeSection,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_section_keyword() {
        assert_eq!(lex("section"), vec![Token::TypeSection, Token::Eof]);
    }

    #[test]
    fn test_line_comment_skipped() {
        assert_eq!(
            lex("var // this is ignored\nport"),
            vec![Token::Var, Token::Ident("port".into()), Token::Eof]
        );
    }

    #[test]
    fn test_block_comment_skipped() {
        assert_eq!(
            lex("var /* ignored */ port"),
            vec![Token::Var, Token::Ident("port".into()), Token::Eof]
        );
    }

    #[test]
    fn test_line_comment_collected_as_trivia() {
        let (tokens, comments) =
            Lexer::new("var x: int = 1; // trailing\n// standalone\nvar y: int = 2;")
                .tokenize_with_comments()
                .expect("lex failed");
        // tokens still work
        assert!(tokens.iter().any(|t| t.token == Token::Var));
        // two comments
        assert_eq!(comments.len(), 2, "got: {:?}", comments);
        assert!(comments[0].is_trailing, "first should be trailing");
        assert_eq!(comments[0].line, 1);
        assert!(!comments[1].is_trailing, "second should be standalone");
        assert_eq!(comments[1].line, 2);
        assert!(
            comments[1].text.contains("standalone"),
            "text: {:?}",
            comments[1].text
        );
    }

    #[test]
    fn test_unclosed_block_comment() {
        let result = Lexer::new("/* not closed").tokenize();
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("unterminated block comment"), "got: {msg}");
    }

    #[test]
    fn test_unterminated_string() {
        let result = Lexer::new("\"not closed").tokenize();
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("unterminated string"), "got: {msg}");
    }

    #[test]
    fn test_optional_field() {
        assert_eq!(
            lex("log_level?: string"),
            vec![
                Token::Ident("log_level".into()),
                Token::Question,
                Token::Colon,
                Token::TypeStr,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn test_arith_and_fallback() {
        assert_eq!(
            lex("30 * 3 ?? 90"),
            vec![
                Token::IntLit(30),
                Token::Star,
                Token::IntLit(3),
                Token::QuestionQuestion,
                Token::IntLit(90),
                Token::Eof,
            ]
        );
    }

    #[test]
    fn lex_new_tokens() {
        let cases: &[(&str, Token)] = &[
            ("->", Token::Arrow),
            ("==", Token::EqEq),
            ("!=", Token::NotEq),
            ("<=", Token::LtEq),
            (">=", Token::GtEq),
            ("&&", Token::AndAnd),
            ("||", Token::OrOr),
            ("!", Token::Bang),
            ("<", Token::Lt),
            (">", Token::Gt),
        ];
        for (src, expected) in cases {
            let tokens = Lexer::new(src).tokenize().unwrap();
            assert_eq!(tokens[0].token, *expected, "failed on {src:?}");
        }
    }

    #[test]
    fn lexes_fn_and_fat_arrow_for_closures() {
        let tokens = lex("fn(x: int) -> int => x + 1");
        assert!(tokens.contains(&Token::KwFn));
        assert!(tokens.contains(&Token::FatArrow));
        assert!(tokens.contains(&Token::Arrow));
    }

    #[test]
    fn lex_keywords_function_return_if_else_for_in_break_continue() {
        let cases: &[(&str, Token)] = &[
            ("function", Token::KwFunction),
            ("async", Token::KwAsync),
            ("await", Token::KwAwait),
            ("return", Token::KwReturn),
            ("if", Token::KwIf),
            ("else", Token::KwElse),
            ("for", Token::KwFor),
            ("while", Token::KwWhile),
            ("const", Token::KwConst),
            ("loop", Token::KwLoop),
            ("in", Token::KwIn),
            ("break", Token::KwBreak),
            ("continue", Token::KwContinue),
            ("try", Token::KwTry),
            ("catch", Token::KwCatch),
        ];
        for (src, expected) in cases {
            let tokens = Lexer::new(src).tokenize().unwrap();
            assert_eq!(tokens[0].token, *expected, "failed on {src:?}");
        }
    }

    #[test]
    fn minus_not_arrow() {
        let tokens = Lexer::new("x - y").tokenize().unwrap();
        assert_eq!(tokens[1].token, Token::Minus);
    }

    #[test]
    fn eq_not_eqeq() {
        let tokens = Lexer::new("x = 1").tokenize().unwrap();
        assert_eq!(tokens[1].token, Token::Eq);
    }

    #[test]
    fn lex_at_sign() {
        let tokens = Lexer::new("@").tokenize().unwrap();
        assert_eq!(tokens[0].token, Token::At);
    }

    #[test]
    fn lex_hash_bracket() {
        let tokens = Lexer::new("#[emit]").tokenize().unwrap();
        assert_eq!(tokens[0].token, Token::HashBracket);
        assert_eq!(tokens[1].token, Token::Ident("emit".to_string()));
        assert_eq!(tokens[2].token, Token::RBracket);
    }

    #[test]
    fn bare_hash_is_still_a_lex_error() {
        assert!(Lexer::new("#x").tokenize().is_err());
    }

    #[test]
    fn lex_at_before_ident() {
        let tokens = Lexer::new("@SchemaFile").tokenize().unwrap();
        assert_eq!(tokens[0].token, Token::At);
        assert_eq!(tokens[1].token, Token::Ident("SchemaFile".to_string()));
    }

    #[test]
    fn run_block_preserves_quotes_pipes_redirects_braces_and_interpolation() {
        let src = r#"run bash {
    echo "hello world" | grep hi > out.txt;
    if [ -f x ]; then { echo nested; }; fi;
    cargo run -- --port ${port} $HOME #{HOME:-x};
};"#;
        let tokens = lex(src);

        assert_eq!(tokens[0], Token::Ident("run".into()));
        assert_eq!(tokens[1], Token::Ident("bash".into()));
        assert_eq!(tokens[2], Token::RunStart);
        assert_eq!(tokens.last(), Some(&Token::Eof));
        assert!(tokens.contains(&Token::RunEnd));

        let fragments: Vec<&str> = tokens
            .iter()
            .filter_map(|t| match t {
                Token::ShellFragment(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let joined = fragments.join("");
        assert!(joined.contains(r#"echo "hello world" | grep hi > out.txt;"#));
        assert!(joined.contains("if [ -f x ]; then { echo nested; }; fi;"));
        assert!(joined.contains("$HOME"));
        // Escapes stay verbatim at the lexer boundary; lowering owns their semantics.
        assert!(joined.contains("#{HOME:-x}"));

        // `${port}` must have become a real interpolation island, not shell text.
        assert!(tokens.contains(&Token::InterpolStart));
        assert!(tokens.contains(&Token::Ident("port".into())));
        assert!(!joined.contains("${port}"));
    }

    #[test]
    fn run_without_shell_word_enters_native_shell_body() {
        let tokens = lex("run { echo hi; };");
        assert_eq!(tokens[0], Token::Ident("run".into()));
        assert_eq!(tokens[1], Token::ShellBlockStart);
        assert!(tokens.contains(&Token::ShellBlockEnd));
        assert!(!tokens.contains(&Token::RunStart));
    }

    #[test]
    fn run_bash_enters_raw_body() {
        let tokens = lex("run bash { echo hi; };");
        assert_eq!(
            tokens[..3],
            [
                Token::Ident("run".into()),
                Token::Ident("bash".into()),
                Token::RunStart
            ]
        );
        assert!(tokens.contains(&Token::RunEnd));
    }

    #[test]
    fn run_headers_with_shell_and_os_words_lex_as_idents() {
        let a = lex("run bash macos { x; };");
        assert_eq!(
            a[..4],
            [
                Token::Ident("run".into()),
                Token::Ident("bash".into()),
                Token::Ident("macos".into()),
                Token::RunStart
            ]
        );
        let b = lex("run windows { x; };");
        assert_eq!(
            b[..3],
            [
                Token::Ident("run".into()),
                Token::Ident("windows".into()),
                Token::ShellBlockStart
            ]
        );
    }

    #[test]
    fn run_block_does_not_swallow_the_rest_of_the_file() {
        let tokens = lex("run bash { echo hi; }; var x: int = 1;");
        assert_eq!(
            tokens,
            vec![
                Token::Ident("run".into()),
                Token::Ident("bash".into()),
                Token::RunStart,
                Token::ShellFragment(" echo hi; ".into()),
                Token::RunEnd,
                Token::Semicolon,
                Token::Var,
                Token::Ident("x".into()),
                Token::Colon,
                Token::TypeInt,
                Token::Eq,
                Token::IntLit(1),
                Token::Semicolon,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn bare_run_identifier_without_brace_is_not_special_cased() {
        // `run` used as an ordinary identifier (no `{` immediately after) must
        // lex like any other identifier — the raw-mode heuristic only fires
        // on `run` directly followed by `{`.
        let tokens = lex("var run: int = 1;");
        assert_eq!(
            tokens,
            vec![
                Token::Var,
                Token::Ident("run".into()),
                Token::Colon,
                Token::TypeInt,
                Token::Eq,
                Token::IntLit(1),
                Token::Semicolon,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn unterminated_run_block_is_a_lex_error() {
        let result = Lexer::new("run bash { echo hi;").tokenize();
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("unterminated run block"), "got: {msg}");
    }

    #[test]
    fn shell_block_tokenizes_bare_words() {
        assert_eq!(
            lex("__shell { echo hello; }"),
            vec![
                Token::ShellBlockStart,
                Token::ShellWord("echo".into()),
                Token::ShellWord("hello".into()),
                Token::Semicolon,
                Token::ShellBlockEnd,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn shell_block_keeps_a_quoted_argument_as_one_word() {
        let tokens = lex(r#"__shell { rm "my file.txt"; }"#);
        assert_eq!(tokens[2], Token::ShellWord("my file.txt".into()));
    }

    #[test]
    fn shell_block_tokenizes_pipeline_and_redirect_operators() {
        assert_eq!(
            lex("__shell { cat input | grep x > out >> log 2> err; }"),
            vec![
                Token::ShellBlockStart,
                Token::ShellWord("cat".into()),
                Token::ShellWord("input".into()),
                Token::ShellPipe,
                Token::ShellWord("grep".into()),
                Token::ShellWord("x".into()),
                Token::Gt,
                Token::ShellWord("out".into()),
                Token::ShellRedirectAppend,
                Token::ShellWord("log".into()),
                Token::ShellRedirectStderr,
                Token::ShellWord("err".into()),
                Token::Semicolon,
                Token::ShellBlockEnd,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn shell_background_command_terminates_before_following_spar_statement() {
        let tokens = Lexer::new(
            r#"__shell {
                sleep 1 &
                println(value: "done");
            }"#,
        )
        .tokenize()
        .expect("background command followed by Spar call should lex");

        assert!(tokens
            .iter()
            .any(|token| token.token == Token::ShellBackground));
        assert!(tokens
            .iter()
            .any(|token| matches!(&token.token, Token::Ident(name) if name == "println")));
    }

    #[test]
    fn shell_background_command_can_be_followed_by_another_native_command() {
        let tokens = Lexer::new("__shell { sleep 1 & echo done; }")
            .tokenize()
            .expect("background list separator should lex");
        let words = tokens
            .iter()
            .filter_map(|token| match &token.token {
                Token::ShellWord(word) => Some(word.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(words, vec!["sleep", "1", "echo", "done"]);
        assert_eq!(
            tokens
                .iter()
                .filter(|token| token.token == Token::ShellBackground)
                .count(),
            1
        );
    }

    #[test]
    fn command_is_an_ordinary_identifier() {
        let tokens: Vec<Token> = Lexer::new("var command: int = 1;")
            .tokenize()
            .unwrap()
            .into_iter()
            .map(|t| t.token)
            .collect();
        assert!(!tokens.contains(&Token::ShellMarker));
        assert!(tokens.contains(&Token::Ident("command".into())));
    }

    #[test]
    fn tilde_marker_lexes_as_command_start() {
        let tokens: Vec<Token> =
            Lexer::new("function f() -> int {\n    ~ echo hi;\n    return 0;\n};")
                .tokenize()
                .unwrap()
                .into_iter()
                .map(|t| t.token)
                .collect();
        assert!(tokens.contains(&Token::ShellMarker));
    }

    #[test]
    fn tilde_marker_span_is_one_byte() {
        let tokens = Lexer::new("function f() -> int {\n    ~ echo hi;\n    return 0;\n};")
            .tokenize()
            .unwrap();
        let marker = tokens
            .iter()
            .find(|t| t.token == Token::ShellMarker)
            .unwrap();
        assert_eq!(marker.span.end - marker.span.start, 1);
    }

    #[test]
    fn tilde_marker_only_at_statement_boundaries() {
        assert!(Lexer::new("a ~ b;").tokenize().is_err());
        assert!(Lexer::new("var x = ~ echo hi;").tokenize().is_err());
        for src in [
            "~ echo hi;",
            "var a = 1; ~ echo hi;",
            "function f() -> int { if true { ~ echo yes; }; return 0; };",
        ] {
            let tokens = Lexer::new(src).tokenize().unwrap();
            assert!(
                tokens.iter().any(|t| t.token == Token::ShellMarker),
                "{src}"
            );
        }
    }

    #[test]
    fn tilde_in_comment_user_and_interpolation_is_not_a_marker() {
        let tokens: Vec<Token> = Lexer::new("function f() -> int {\n    // ~ x\n    return 0;\n};")
            .tokenize()
            .unwrap()
            .into_iter()
            .map(|t| t.token)
            .collect();
        assert!(!tokens.contains(&Token::ShellMarker));
        let tokens: Vec<Token> = Lexer::new(
            "function f() -> ShellResult<int, string> {\n    ls ~user;\n    return ok(value: 0);\n};",
        )
        .tokenize()
        .unwrap()
        .into_iter()
        .map(|t| t.token)
        .collect();
        assert_eq!(
            tokens.iter().filter(|t| **t == Token::ShellMarker).count(),
            1
        );
        assert!(Lexer::new("var s = \"${ ~ }\";").tokenize().is_err());
    }

    #[test]
    fn tilde_in_words_is_not_a_marker() {
        for src in ["cd ~;", "ls ~/projects;", "echo \"~ x\";"] {
            let wrapped = format!("function f() -> ShellResult<int, string> {{\n    {src}\n    return ok(value: 0);\n}};");
            let tokens: Vec<Token> = Lexer::new(&wrapped)
                .tokenize()
                .unwrap()
                .into_iter()
                .map(|t| t.token)
                .collect();
            assert_eq!(
                tokens.iter().filter(|t| **t == Token::ShellMarker).count(),
                1,
                "{src}: only the inserted ~ prefix"
            );
        }
    }

    #[test]
    fn marker_uses_the_native_command_tokenizer() {
        assert_eq!(
            lex(r#"~ echo "hello world";"#),
            vec![
                Token::ShellMarker,
                Token::ShellWord("echo".into()),
                Token::ShellWord("hello world".into()),
                Token::Semicolon,
                Token::Eof,
            ]
        );
    }

    #[test]
    fn shell_return_type_does_not_enter_command_mode() {
        let tokens = lex("function main() -> __shell { return __shell {}; };");
        assert_eq!(tokens[5], Token::TypeShell);
        assert_eq!(tokens[6], Token::LBrace);
        assert!(tokens.contains(&Token::ShellBlockStart));
    }

    #[test]
    fn unterminated_shell_block_is_a_lex_error() {
        let err = Lexer::new("__shell { echo hi;")
            .tokenize()
            .expect_err("unterminated shell block must fail");
        assert!(
            matches!(err, SparError::LexError { .. })
                && err.to_string().contains("unterminated shell block"),
            "got: {err}"
        );
    }

    #[test]
    fn an_open_quote_in_a_shell_block_is_reported_as_an_unterminated_quote() {
        let err = Lexer::new("__shell { echo it\u{27}s }")
            .tokenize()
            .expect_err("open quote must fail");
        assert!(err.to_string().contains("unterminated quote"), "got: {err}");
        assert!(!err.to_string().contains("shell block"), "got: {err}");
    }

    #[test]
    fn bare_brace_inside_shell_block_is_a_lex_error() {
        let err = Lexer::new("__shell { echo {; }")
            .tokenize()
            .expect_err("bare command-word braces must fail");
        assert!(
            matches!(err, SparError::LexError { .. }) && err.to_string().contains("brace"),
            "got: {err}"
        );
    }

    #[test]
    fn lex_error_inside_a_native_shell_block_reports_its_real_line() {
        let source = "var a: int = 1;\n\ntask T {\n    run {\n        echo one;\n        echo two;\n        #!/usr/bin/env bash\n        echo three;\n    };\n};\n";
        let error = Lexer::new(source).tokenize().expect_err("must fail");
        let SparError::LexError { span, .. } = error else {
            panic!("expected a lex error");
        };
        assert_eq!(span.line, 7, "span: {span:?}");
    }
}

#[cfg(test)]
mod optional_semicolon_tests {
    use super::*;

    #[test]
    fn error_on_a_line_with_an_inserted_semicolon_points_at_the_users_text() {
        let source = "function f() -> ShellResult<int, string> {\n    var n: int = 2\n    var m: int = `\n    return ok(value: 0)\n}\n";
        let error = Lexer::new(source).tokenize().expect_err("must fail");
        let SparError::LexError { span, .. } = error else {
            panic!("expected a lex error");
        };
        let tick = source.find('`').unwrap();
        assert_eq!(span.start, tick, "span: {span:?}");
        assert_eq!(span.line, 3, "span: {span:?}");
    }

    #[test]
    fn inserted_semicolon_goes_before_a_trailing_comment() {
        let body = "\n    return ok(value: 0) // done\n";
        let (normalized, _) = normalize_shell_body_tracked(body, true);
        assert_eq!(normalized, "\n    return ok(value: 0); // done\n");
        let (strict, _) = normalize_shell_body_tracked(body, false);
        assert_eq!(strict, "\n    return ok(value: 0) // done\n");
    }

    #[test]
    fn tokens_after_an_inserted_semicolon_keep_their_source_spans() {
        let source = "function f() -> ShellResult<int, string> {\n    var n: int = 2\n    var m: int = 3 // c\n    echo hi\n    return ok(value: m)\n}\n";
        let tokens = Lexer::new(source).tokenize().expect("lex");
        let mut checked = 0;
        for token in &tokens {
            let slice = &source[token.span.start..token.span.end];
            match &token.token {
                Token::Ident(name) if name == "m" || name == "n" || name == "ok" => {
                    assert_eq!(slice, name.as_str());
                    checked += 1;
                }
                Token::KwReturn => {
                    assert_eq!(slice, "return");
                    checked += 1;
                }
                _ => {}
            }
        }
        assert!(checked >= 5, "checked {checked}");
    }

    fn normalized(body: &str) -> String {
        normalize_shell_body_tracked(body, true).0
    }

    #[test]
    fn native_glob_line_does_not_swallow_the_next_line() {
        assert_eq!(
            normalized("\n    ls *\n    return ok(value: 0)\n"),
            "\n    ~ ls *;\n    return ok(value: 0);\n"
        );
    }

    #[test]
    fn trailing_pipe_and_and_continue_a_command() {
        assert_eq!(
            normalized("\n    echo a |\n        grep a\n"),
            "\n    ~ echo a | grep a;\n"
        );
        assert_eq!(
            normalized("\n    echo a &&\n        echo b\n"),
            "\n    ~ echo a && echo b;\n"
        );
    }

    #[test]
    fn trailing_operator_or_comma_continues_a_spar_statement() {
        let out = normalized("\n    var x: int = 1 +\n    2\n    return ok(value: x)\n");
        assert_eq!(
            out,
            "\n    var x: int = 1 +\n    2;\n    return ok(value: x);\n"
        );
        let out = normalized("\n    var y: int = f(1,\n    2)\n");
        assert_eq!(out, "\n    var y: int = f(1,\n    2);\n");
    }

    #[test]
    fn explicit_marker_line_without_semicolon_gets_no_second_marker() {
        assert_eq!(normalized("\n    ~ echo hi\n"), "\n    ~ echo hi;\n");
    }
}
