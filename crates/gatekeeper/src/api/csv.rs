//! Tables that a spreadsheet opens.

pub(super) fn push_line<'a>(csv: &mut String, cells: impl IntoIterator<Item = &'a str>) {
    for (n, cell) in cells.into_iter().enumerate() {
        if n > 0 {
            csv.push(',');
        }
        push_cell(csv, cell);
    }
    csv.push_str("\r\n");
}

/// A `'` stands before what a spreadsheet would take for a formula (design step 12). With some
/// regional settings it splits at `;`, also within quotes that begin before the `;`, so what
/// follows one is treated like the start of the cell.
fn push_cell(csv: &mut String, cell: &str) {
    let is_quoted = cell.contains([',', '"', '\r', '\n']);
    if is_quoted {
        csv.push('"');
    }
    let mut is_start = true;
    for c in cell.chars() {
        if is_start && matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r') {
            csv.push('\'');
            is_start = false;
        } else {
            // After a `;` a spreadsheet takes quotes away, and maybe white space.
            is_start = c == ';' || is_start && (c == '"' || c.is_whitespace());
        }
        if c == '"' {
            csv.push('"');
        }
        csv.push(c);
    }
    if is_quoted {
        csv.push('"');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_cannot_start_a_formula_or_end_early() {
        for (cell, expected) in [
            ("alice", "alice"),
            ("", ""),
            ("a=b", "a=b"),
            ("=1+1", "'=1+1"),
            ("+1", "'+1"),
            ("-1", "'-1"),
            ("@sum", "'@sum"),
            ("\tx", "'\tx"),
            ("\rx", "\"'\rx\""),
            ("a,b", "\"a,b\""),
            ("=1,2", "\"'=1,2\""),
            ("x;y=1", "x;y=1"),
            ("x;=1+1;-y;z", "x;'=1+1;'-y;z"),
            ("a; \u{a0}@sum", "a; \u{a0}'@sum"),
            ("a,b;+1", "\"a,b;'+1\""),
            // A reader that splits at `;` drops the two quotes and is left with the formula.
            ("x;\"=1+1", "\"x;\"\"'=1+1\""),
            ("say \"hi\"", "\"say \"\"hi\"\"\""),
            ("a\nb", "\"a\nb\""),
        ] {
            let mut csv = String::new();
            push_cell(&mut csv, cell);
            assert_eq!(csv, expected, "{cell:?}");
        }
    }
}
