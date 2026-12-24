// Console scrollback, ported from src/shared/terminalBuffer.ts: keep the last
// TERMINAL_BUFFER_LIMIT bytes and drop the xterm DOM-renderer garbage that a
// webview can emit on redraw.
pub const TERMINAL_BUFFER_LIMIT: usize = 160_000;
/// How far a buffer may outgrow the limit before its head is cut. Cutting moves
/// the whole tail, so doing it per chunk made every printed line cost 160 KB.
const TRIM_SLACK: usize = 32_000;
const DOM_RENDERER_LEAK: &str = ".xterm-dom-renderer-owner-";

pub fn contains_dom_renderer_leak(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let mut start = 0;
    while let Some(index) = lower[start..].find(DOM_RENDERER_LEAK) {
        let after = start + index + DOM_RENDERER_LEAK.len();
        if lower[after..].starts_with(|character: char| character.is_ascii_digit()) {
            return true;
        }
        start = after;
    }
    false
}

/// Append in place: the usual chunk only costs its own length. Returns whether
/// the chunk was kept.
pub fn append_terminal_buffer(buffer: &mut String, chunk: &str) -> bool {
    if contains_dom_renderer_leak(chunk) {
        return false;
    }
    buffer.push_str(chunk);
    if buffer.len() > TERMINAL_BUFFER_LIMIT + TRIM_SLACK {
        let mut cut = buffer.len() - TERMINAL_BUFFER_LIMIT;
        while !buffer.is_char_boundary(cut) {
            cut += 1;
        }
        buffer.drain(..cut);
    }
    true
}

pub fn sanitize_terminal_buffer(buffer: String) -> String {
    if !contains_dom_renderer_leak(&buffer) {
        return buffer;
    }
    buffer
        .split('\n')
        .filter(|line| !contains_dom_renderer_leak(line) && !line.contains(".xterm-rows span"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_tail_of_a_long_buffer() {
        let mut buffer = String::new();
        for _ in 0..100 {
            append_terminal_buffer(&mut buffer, &"a".repeat(8_000));
            assert!(buffer.len() <= TERMINAL_BUFFER_LIMIT + TRIM_SLACK);
        }
        append_terminal_buffer(&mut buffer, "bcd");
        assert!(buffer.len() >= TERMINAL_BUFFER_LIMIT);
        assert!(buffer.ends_with("abcd"));
    }

    #[test]
    fn never_cuts_inside_a_character() {
        let mut buffer = "é".repeat((TERMINAL_BUFFER_LIMIT + TRIM_SLACK) / 2);
        append_terminal_buffer(&mut buffer, "x");
        assert!(buffer.len() <= TERMINAL_BUFFER_LIMIT);
        assert!(buffer.starts_with('é') && buffer.ends_with("éx"));
    }

    #[test]
    fn drops_dom_renderer_leak_output() {
        let mut buffer = "kept".to_string();
        append_terminal_buffer(&mut buffer, "junk .xterm-dom-renderer-owner-12 junk");
        assert_eq!(buffer, "kept");
        let sanitized = sanitize_terminal_buffer("ok\nbad .xterm-dom-renderer-owner-3\nspan .xterm-rows span x".into());
        assert_eq!(sanitized, "ok");
    }
}
