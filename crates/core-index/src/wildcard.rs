/*
* For many queries we will want to support
* things like architect* to also return architecture and architects instead of just the plain
* architect, so we create wildcard tokens to support those features
*/
use core_timing::timed;

use crate::posting::PostingList;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WildcardToken {
    Literal(String),
    Any,
    One,
    OneOf(Vec<char>),
}
impl WildcardToken{
    fn matched_length(&self, rest: &[char]) -> Option<usize> {
        match self {
            Self::Any => None, // handled in `matches`
            Self::Literal(literal) => {
                let length = literal.chars().count();
                let window = rest.get(..length)?;
                window.iter().copied().eq(literal.chars()).then_some(length)
            }
            Self::One => rest.first().map(|_| 1),
            Self::OneOf(allowed) => rest
                .first()
                .filter(|character| allowed.contains(character))
                .map(|_| 1),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WildcardPattern {
    tokens: Vec<WildcardToken>,
}
pub const MAX_PATTERN_TERMS: usize = 128;
impl WildcardPattern {
    #[timed(search)]
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let mut tokens = Vec::new();
        let mut literal = String::new();
        let mut chars = input.chars();

        while let Some(ch) = chars.next() {
            match ch {
                '*' => {
                    if !literal.is_empty() {
                        tokens.push(WildcardToken::Literal(std::mem::take(&mut literal)));
                    }
                    if !matches!(tokens.last(), Some(WildcardToken::Any)) {
                        tokens.push(WildcardToken::Any);
                    }
                }
                '?' => {
                    if !literal.is_empty() {
                        tokens.push(WildcardToken::Literal(std::mem::take(&mut literal)));
                    }
                    tokens.push(WildcardToken::One);
                }
                '[' => {
                    if !literal.is_empty() {
                        tokens.push(WildcardToken::Literal(std::mem::take(&mut literal)));
                    }

                    let mut set = Vec::new();
                    for inner in chars.by_ref() {
                        if inner == ']' {
                            break;
                        }
                        set.push(inner);
                    }

                    tokens.push(WildcardToken::OneOf(set));
                }
                _ => literal.push(ch),
            }
        }

        if !literal.is_empty() {
            tokens.push(WildcardToken::Literal(literal));
        }

        Self { tokens }
    }

    #[must_use]
    pub fn prefix(&self) -> &str {
        match self.tokens.first() {
            Some(WildcardToken::Literal(s)) => s,
            _ => "",
        }
    }

    #[must_use]
    pub const fn is_prefix_only(&self) -> bool {
        matches!(
            self.tokens.as_slice(),
            [WildcardToken::Literal(_), WildcardToken::Any]
        )
    }

    #[timed(search)]
    #[must_use]
    pub fn matches(&self, word: &str) -> bool {
        let characters: Vec<char> = word.chars().collect();
        let mut token_index = 0;
        let mut character_index = 0;
        // the token after the last `*`, and where that `*` currently ends
        let mut last_star: Option<(usize, usize)> = None;

        loop {
            match self.tokens.get(token_index) {
                Some(WildcardToken::Any) => {
                    token_index += 1;
                    last_star = Some((token_index, character_index));
                    continue;
                }
                Some(token) => {
                    let rest = characters.get(character_index..).unwrap_or_default();
                    if let Some(length) = token.matched_length(rest) {
                        token_index += 1;
                        character_index += length;
                        continue;
                    }
                }
                None if character_index == characters.len() => return true,
                None => {}
            }

            // mismatch: the last `*` takes one more character, then try again
            let Some((token_after_star, star_end)) = last_star else {
                return false;
            };
            if star_end >= characters.len() {
                return false;
            }
            last_star = Some((token_after_star, star_end + 1));
            token_index = token_after_star;
            character_index = star_end + 1;
        }
    }

    
}
/// The postings of the `MAX_PATTERN_TERMS` terms in the most documents, as one list.
/// Ties are broken by term so the result doesn't depend on map order.
pub(crate) fn capped_union(mut matches: Vec<(&str, &PostingList)>) -> PostingList {
    matches.sort_unstable_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));
    matches.truncate(MAX_PATTERN_TERMS);

    let mut items = Vec::new();
    for (_, postings) in matches {
        items.extend_from_slice(postings.items());
    }
    PostingList::from_items(items)
}
