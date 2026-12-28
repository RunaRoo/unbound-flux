//! Lua 5.3 -> Lua 5.5 source compatibility. Lua 5.5 makes numeric/generic
//! `for` control variables read-only; Starbound 1.4.4 scripts (Lua 5.3)
//! assign to them. The rewrite renames the control variables and rebinds
//! them as ordinary locals on the same line (line numbers are preserved).

/// Lua 5.3 compatibility for the Lua 5.5 VM: in Lua 5.5 the control
/// variables of `for` loops are read-only, while Starbound's Lua 5.3 scripts
/// assign to them (e.g. `/scripts/actions/flying.lua`). Each loop's control
/// variables are renamed to hidden names and re-declared as ordinary locals
/// right after `do`, on the same line, so behaviour and error line numbers
/// match Lua 5.3. Strings, long strings and comments are skipped.
pub fn lua53_for_loop_compat(source: &str) -> String {
    let b = source.as_bytes();
    let n = b.len();
    // (byte offset, bytes to remove, replacement)
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0usize;
    let mut loop_id = 0usize;

    fn long_bracket(b: &[u8], i: usize) -> Option<usize> {
        // `[` `=`* `[` at i: returns the level.
        if b.get(i) != Some(&b'[') { return None; }
        let mut j = i + 1;
        while b.get(j) == Some(&b'=') { j += 1; }
        if b.get(j) == Some(&b'[') { Some(j - i - 1) } else { None }
    }
    fn skip_long(b: &[u8], i: usize, level: usize) -> usize {
        let mut j = i + level + 2;
        while j < b.len() {
            if b[j] == b']' {
                let mut k = j + 1;
                while k < b.len() && b[k] == b'=' { k += 1; }
                if k < b.len() && b[k] == b']' && k - j - 1 == level { return k + 1; }
            }
            j += 1;
        }
        b.len()
    }
    // Next significant token start (skipping whitespace/comments) from i.
    fn skip_trivia(b: &[u8], mut i: usize) -> usize {
        loop {
            while i < b.len() && (b[i] as char).is_ascii_whitespace() { i += 1; }
            if i + 1 < b.len() && b[i] == b'-' && b[i + 1] == b'-' {
                if let Some(level) = long_bracket(b, i + 2) { i = skip_long(b, i + 2, level); continue; }
                while i < b.len() && b[i] != b'\n' { i += 1; }
                continue;
            }
            return i;
        }
    }
    fn is_ident_start(c: u8) -> bool { c.is_ascii_alphabetic() || c == b'_' }
    fn is_ident(c: u8) -> bool { c.is_ascii_alphanumeric() || c == b'_' }

    // Lexer step: returns (token start, token end, is_identifier) for the
    // token at/after i, skipping trivia and strings as whole tokens.
    fn next_token(b: &[u8], i: usize) -> Option<(usize, usize, bool)> {
        let i = skip_trivia(b, i);
        if i >= b.len() { return None; }
        let c = b[i];
        if is_ident_start(c) {
            let mut j = i + 1;
            while j < b.len() && is_ident(b[j]) { j += 1; }
            return Some((i, j, true));
        }
        if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let mut j = i + 1;
            while j < b.len() {
                let d = b[j];
                if is_ident(d) || d == b'.' { j += 1; continue; }
                if (d == b'+' || d == b'-') && matches!(b[j - 1], b'e' | b'E' | b'p' | b'P') { j += 1; continue; }
                break;
            }
            return Some((i, j, false));
        }
        if c == b'"' || c == b'\'' {
            let mut j = i + 1;
            while j < b.len() && b[j] != c {
                if b[j] == b'\\' { j += 1; }
                if j < b.len() && b[j] == b'\n' && b[j - 1] != b'\\' { break; }
                j += 1;
            }
            return Some((i, (j + 1).min(b.len()), false));
        }
        if let Some(level) = long_bracket(b, i) {
            return Some((i, skip_long(b, i, level), false));
        }
        Some((i, i + 1, false))
    }

    while let Some((s, e, ident)) = next_token(b, i) {
        i = e;
        if !(ident && &b[s..e] == b"for") { continue; }
        // Control variable names.
        let mut names: Vec<(usize, usize)> = Vec::new();
        let mut j = e;
        loop {
            let Some((ns, ne, nid)) = next_token(b, j) else { break };
            if !nid { break; }
            names.push((ns, ne));
            j = ne;
            match next_token(b, j) {
                Some((cs, ce, false)) if &b[cs..ce] == b"," => j = ce,
                _ => break,
            }
        }
        if names.is_empty() { continue; }
        // Header end: first `do` at block depth 0.
        let mut depth = 0i32;
        let mut k = j;
        let mut header_end = None;
        while let Some((ts, te, tid)) = next_token(b, k) {
            k = te;
            if !tid { continue; }
            match &b[ts..te] {
                b"do" if depth == 0 => { header_end = Some(te); break; }
                b"function" | b"if" | b"repeat" | b"do" => depth += 1,
                b"end" | b"until" => depth -= 1,
                _ => {}
            }
        }
        let Some(header_end) = header_end else { continue };
        loop_id += 1;
        let mut originals = Vec::new();
        let mut hidden = Vec::new();
        for (index, (ns, ne)) in names.iter().enumerate() {
            let name = String::from_utf8_lossy(&b[*ns..*ne]).into_owned();
            let h = format!("__flux_for{loop_id}_{index}");
            edits.push((*ns, ne - ns, h.clone()));
            originals.push(name);
            hidden.push(h);
        }
        edits.push((header_end, 0, format!(" local {} = {};", originals.join(", "), hidden.join(", "))));
        // Continue scanning inside the header too (nested loops in it are rare
        // but handled since we resume right after the names).
        i = j;
    }
    if edits.is_empty() { return source.to_owned(); }
    edits.sort_by_key(|e| e.0);
    let mut out = String::with_capacity(n + edits.len() * 24);
    let mut last = 0usize;
    for (at, remove, text) in edits {
        out.push_str(&source[last..at]);
        out.push_str(&text);
        last = at + remove;
    }
    out.push_str(&source[last..]);
    out
}
