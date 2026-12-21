// Console scrollback, ported from src/shared/terminalBuffer.ts: keep the last
// TERMINAL_BUFFER_LIMIT characters and drop the xterm DOM-renderer garbage that
// a webview can emit on redraw.
pub const TERMINAL_BUFFER_LIMIT: usize = 160_000;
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

pub fn append_terminal_buffer(buffer: String, chunk: &str) -> String {
    if contains_dom_renderer_leak(chunk) {
        return buffer;
    }
    let mut next = format!("{buffer}{chunk}");
    let length = next.chars().count();
    if length > TERMINAL_BUFFER_LIMIT {
        next = next.chars().skip(length - TERMINAL_BUFFER_LIMIT).collect();
    }
    next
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
        let buffer = append_terminal_buffer("a".repeat(TERMINAL_BUFFER_LIMIT - 2), "bcd");
        assert_eq!(buffer.chars().count(), TERMINAL_BUFFER_LIMIT);
        assert!(buffer.ends_with("abcd"));
    }

    #[test]
    fn drops_dom_renderer_leak_output() {
        let buffer = append_terminal_buffer("kept".into(), "junk .xterm-dom-renderer-owner-12 junk");
        assert_eq!(buffer, "kept");
        let sanitized = sanitize_terminal_buffer("ok\nbad .xterm-dom-renderer-owner-3\nspan .xterm-rows span x".into());
        assert_eq!(sanitized, "ok");
    }
}
