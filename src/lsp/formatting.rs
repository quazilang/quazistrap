// Quazi Programming Language
// Copyright (c) 2026 quazilang
// SPDX-License-Identifier: 0BSD

use tower_lsp::lsp_types::{Position, Range, TextEdit};

use crate::lsp::span::document_end_position;

/// Whole-document formatting; a source with a lexical error is left as is.
pub fn format_document(source: &str, options: &crate::formatter::FormatOptions) -> Option<Vec<TextEdit>> {
    let Ok(formatted) = crate::formatter::format_source_with(source, options) else {
        return Some(vec![]);
    };
    if formatted == source {
        return Some(vec![]);
    }
    Some(vec![TextEdit {
        range: Range {
            start: Position::new(0, 0),
            end: document_end_position(source),
        },
        new_text: formatted,
    }])
}

#[cfg(test)]
mod tests {
    use super::format_document;
    use tower_lsp::lsp_types::Position;

    #[test]
    fn replacement_range_uses_utf16_and_trailing_newline_end() {
        let source = "fn main(){\n    print(\"🚀\");\n}  \n";
        let edit = format_document(source, &Default::default())
            .expect("formatter response")
            .into_iter()
            .next()
            .expect("formatting edit");
        assert_eq!(edit.range.end, Position::new(3, 0));
    }
}
