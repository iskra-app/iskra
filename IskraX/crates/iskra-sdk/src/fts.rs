use serde::Serialize;

use crate::SdkError;

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct NativeSearchHit {
    pub room: String,
    pub message: String,
    pub text: String,
}

pub(crate) fn expression(query: &str) -> Result<Option<String>, SdkError> {
    if query.len() > 512 || query.contains('\0') {
        return Err(SdkError::InvalidRequest);
    }
    let words: Vec<_> = query
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .collect();
    if words.is_empty() {
        return Ok(None);
    }
    if words.len() > 16 {
        return Err(SdkError::InvalidRequest);
    }
    // User input stays a sequence of literal prefix terms.
    Ok(Some(
        words
            .iter()
            .map(|term| format!("\"{}\"*", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND "),
    ))
}
