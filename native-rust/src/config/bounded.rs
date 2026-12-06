use anyhow::{Context, Result, bail, ensure};

pub const MAX_CONFIG_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_CONFIG_DEPTH: usize = 64;
pub const MAX_CONFIG_SOURCE_BYTES: usize = 32 * 1024 * 1024;

pub(super) fn source_size(bytes: u64) -> Result<()> {
    ensure!(
        bytes <= MAX_CONFIG_SOURCE_BYTES as u64,
        "配置输入超过 {MAX_CONFIG_SOURCE_BYTES} 字节上限"
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Lexical {
    Code,
    Quoted { delimiter: char, escaped: bool },
    LineComment,
    BlockComment,
}

/// Bounds recursive deserialization before JSON5 or serde creates any nested values.
/// Strings and comments follow JSON5 lexical rules: https://spec.json5.org/#lexical-grammar
pub(super) fn json_span(input: &str) -> Result<&str> {
    ensure!(
        input.len() <= MAX_CONFIG_BYTES,
        "配置 JSON 超过 {MAX_CONFIG_BYTES} 字节上限"
    );
    let mut lexical = Lexical::Code;
    let mut characters = input.char_indices().peekable();
    let mut brackets = Vec::with_capacity(MAX_CONFIG_DEPTH);
    let mut start = None;
    let mut end = None;
    while let Some((index, character)) = characters.next() {
        match lexical {
            Lexical::Quoted { delimiter, escaped } => {
                lexical = if escaped {
                    Lexical::Quoted {
                        delimiter,
                        escaped: false,
                    }
                } else if character == char::from(92) {
                    Lexical::Quoted {
                        delimiter,
                        escaped: true,
                    }
                } else if character == delimiter {
                    Lexical::Code
                } else {
                    lexical
                };
            }
            Lexical::LineComment => {
                if matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                    lexical = Lexical::Code;
                }
            }
            Lexical::BlockComment => {
                if character == '*' && characters.peek().is_some_and(|(_, next)| *next == '/') {
                    characters.next();
                    lexical = Lexical::Code;
                }
            }
            Lexical::Code => match character {
                '\'' | '"' => {
                    lexical = Lexical::Quoted {
                        delimiter: character,
                        escaped: false,
                    }
                }
                '/' if characters.peek().is_some_and(|(_, next)| *next == '/') => {
                    characters.next();
                    lexical = Lexical::LineComment;
                }
                '/' if characters.peek().is_some_and(|(_, next)| *next == '*') => {
                    characters.next();
                    lexical = Lexical::BlockComment;
                }
                '[' | '{' => {
                    ensure!(end.is_none(), "配置内容含多个 JSON 根节点");
                    start.get_or_insert(index);
                    ensure!(
                        brackets.len() < MAX_CONFIG_DEPTH,
                        "配置 JSON 嵌套超过 {MAX_CONFIG_DEPTH} 层上限"
                    );
                    brackets.push(character);
                }
                ']' | '}' if start.is_some() => {
                    let expected = if character == ']' { '[' } else { '{' };
                    ensure!(brackets.pop() == Some(expected), "配置 JSON 括号不匹配");
                    if brackets.is_empty() {
                        end = Some(index + character.len_utf8());
                    }
                }
                _ => {}
            },
        }
    }
    if !brackets.is_empty() {
        bail!("配置 JSON 括号或字符串未结束");
    }
    let start = start.context("配置内容不是合法 JSON")?;
    let end = end.context("配置内容不是合法 JSON")?;
    Ok(&input[start..end])
}
