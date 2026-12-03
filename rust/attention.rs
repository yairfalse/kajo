use crate::{context::ReviewHandoff, Error, Request, Result, Selection, VERSION};
use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read};

pub const ATTENTION_TOKEN_ENV: &str = "KAJO_ATTENTION_TOKEN";

pub fn issue_attention_token() -> Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[derive(Serialize, Deserialize)]
pub struct AttentionSignal {
    token: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewHandoff>,
}

impl AttentionSignal {
    fn new(token: &str, reason: &str) -> Result<Self> {
        if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::new(
                "Attention requests need a token from a Kajo terminal.",
            ));
        }
        if reason.is_empty() || reason.len() > 256 || reason.chars().any(char::is_control) {
            return Err(Error::new(
                "Enter a single-line attention reason of 1–256 UTF-8 bytes.",
            ));
        }
        Ok(Self {
            token: token.into(),
            reason: reason.into(),
            review: None,
        })
    }

    pub fn request(token: &str, reason: &str) -> Result<Request> {
        Self::request_with_review(token, reason, None)
    }

    pub fn request_with_review(
        token: &str,
        reason: &str,
        review: Option<ReviewHandoff>,
    ) -> Result<Request> {
        let mut signal = Self::new(token, reason.trim())?;
        signal.review = review;
        Ok(Request::new(
            Selection::Attention,
            serde_json::to_string(&signal)?,
            None,
        ))
    }

    pub fn read(request: Request) -> Result<Self> {
        if request.version != VERSION
            || !matches!(request.kind, Selection::Attention)
            || request.directory.is_some()
            || request.value.len() > 8192
        {
            return Err(Error::new("Invalid attention request."));
        }
        let signal: Self = serde_json::from_str(&request.value)?;
        if signal.review.is_none() && request.value.len() > 1024 {
            return Err(Error::new("Invalid attention request."));
        }
        let mut validated = Self::new(&signal.token, &signal.reason)?;
        validated.review = signal.review;
        Ok(validated)
    }

    pub fn matches(&self, token: &str) -> bool {
        self.token == token
    }
}
