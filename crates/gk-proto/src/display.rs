//! Text that people see: names, addresses, log entries.

/// The most characters of a name that is chosen for people, such as an organization's.
pub const NAME_CHARS: usize = 100;

/// Whether `text` has at most `max` characters and none that [`is_unsafe`]. It may be empty.
pub fn is_valid_name(text: &str, max: usize) -> bool {
    text.chars().count() <= max && !text.contains(is_unsafe)
}

/// Whether `c` could make displayed text look like something else: a control character, a line
/// separator or a Unicode format character (`Cf`), which is invisible or reorders its line.
pub fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}'
                | '\u{600}'..='\u{605}'
                | '\u{61c}'
                | '\u{6dd}'
                | '\u{70f}'
                | '\u{890}'..='\u{891}'
                | '\u{8e2}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206f}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{110bd}'
                | '\u{110cd}'
                | '\u{13430}'..='\u{1343f}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0001}'
                | '\u{e0020}'..='\u{e007f}'
        )
}
