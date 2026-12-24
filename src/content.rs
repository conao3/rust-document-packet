//! Graphics state balance of page content streams.

/// Unmatched graphics state operators of a content stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StateBalance {
    /// `Q` operators without an earlier `q`.
    pub(crate) unmatched_restores: usize,
    /// `q` operators without a later `Q`.
    pub(crate) unmatched_saves: usize,
}

impl StateBalance {
    pub(crate) fn is_balanced(self) -> bool {
        self == Self::default()
    }
}

fn is_space(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn skip_literal_string(content: &[u8], mut position: usize) -> usize {
    let mut depth = 1;
    while depth > 0 && position < content.len() {
        match content[position] {
            b'\\' => position += 1,
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => (),
        }
        position += 1;
    }
    position
}

/// Returns the position after the `EI` that ends the inline image data starting at `position`.
fn skip_inline_image(content: &[u8], position: usize) -> usize {
    (position..content.len())
        .find(|&index| {
            content[index..].starts_with(b"EI")
                && index > 0
                && is_space(content[index - 1])
                && content
                    .get(index + 2)
                    .is_none_or(|&byte| is_space(byte) || is_delimiter(byte))
        })
        .map_or(content.len(), |index| index + 2)
}

/// Counts unmatched `q` and `Q` operators, ignoring strings, names, comments, and inline images.
pub(crate) fn state_balance(content: &[u8]) -> StateBalance {
    let mut balance = StateBalance::default();
    let mut position = 0;
    while let Some(&byte) = content.get(position) {
        match byte {
            b'%' => {
                position += content[position..]
                    .iter()
                    .position(|byte| matches!(byte, b'\n' | b'\r'))
                    .unwrap_or(content.len() - position);
            }
            b'(' => position = skip_literal_string(content, position + 1),
            b'<' if content.get(position + 1) != Some(&b'<') => {
                position += content[position..]
                    .iter()
                    .position(|&byte| byte == b'>')
                    .map_or(content.len() - position, |length| length + 1);
            }
            b'<' => position += 2,
            byte if is_space(byte) || (is_delimiter(byte) && byte != b'/') => position += 1,
            _ => {
                let start = position;
                position += 1;
                while content
                    .get(position)
                    .is_some_and(|&byte| !is_space(byte) && !is_delimiter(byte))
                {
                    position += 1;
                }
                match &content[start..position] {
                    b"q" => balance.unmatched_saves += 1,
                    b"Q" if balance.unmatched_saves > 0 => balance.unmatched_saves -= 1,
                    b"Q" => balance.unmatched_restores += 1,
                    b"ID" => position = skip_inline_image(content, position + 1),
                    _ => (),
                }
            }
        }
    }
    balance
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_unmatched_graphics_state_operators() {
        for (content, unmatched_restores, unmatched_saves) in [
            (&b""[..], 0, 0),
            (b"q 1 0 0 1 0 0 cm Q", 0, 0),
            (b"q q Q", 0, 1),
            (b"Q\nQ q", 2, 1),
            (b"(q \\) q (q) q) Tj /q gs /Q gs % q q\nq", 0, 1),
            (b"<71 20 71> Tj <</q 1 /K (q)>> BDC EMC[(q)-1(Q)]TJ", 0, 0),
            (b"q BI /W 1 /H 1 ID q q \xffQ EIx q\nEI Q", 0, 0),
            (b"q(unterminated q", 0, 1),
            (b"q<71", 0, 1),
            (b"q\nBI ID", 0, 1),
        ] {
            assert_eq!(
                state_balance(content),
                StateBalance {
                    unmatched_restores,
                    unmatched_saves
                },
                "{}",
                String::from_utf8_lossy(content)
            );
        }
    }
}
