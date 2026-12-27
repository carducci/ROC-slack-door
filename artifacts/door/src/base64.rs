// `urn:slack:transrept:base64`: a lossless conversion from the binary types the door serves to
// base64 text, so a pipe can carry a file into a sink that takes only UTF-8 or base64 (ledger
// item 501). A caller asks the file source for it with `as=text/x-base64`; the kernel plans it.

use async_trait::async_trait;
use ikigai_core::{ArgRef, Description, Endpoint, Error, Invocation, ReprType, Representation, Result, Verb};
use roc_slack_door::POSTABLE;

/// The resource's name in the door's space.
pub const NAME: &str = "urn:slack:transrept:base64";

/// The type it answers.
pub const TO: &str = "text/x-base64";

/// The bytes as standard-alphabet base64 with padding and no line breaks.
pub fn encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The transreptor: needs only the piped `content`; touches no Slack.
pub struct Base64Endpoint;

#[async_trait]
impl Endpoint for Base64Endpoint {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        if inv.request.verb != Verb::Source {
            return Err(Error::Endpoint(format!("{NAME} takes source only, not {:?}", inv.request.verb)));
        }
        let bytes = match inv.request.args.get("content") {
            Some(ArgRef::Inline(bytes)) => bytes,
            _ => return Err(Error::InvalidArgument { name: "content".to_owned(), detail: "the bytes to encode".to_owned() }),
        };
        Ok(Representation::new(ReprType::new(TO), encode(bytes).into_bytes()).cacheable())
    }

    fn name(&self) -> &str {
        NAME
    }

    fn describe(&self) -> Description {
        let from = POSTABLE.iter().copied().chain(["application/octet-stream"]);
        Description::new("slack-transrept-base64").transreptor(from, [TO])
            .title("Base64")            .summary("Any binary type the door serves as standard padded base64 text, for a sink that takes `encoding=base64`.")
    }
}

#[cfg(test)]
mod tests {
    use super::encode;

    #[test]
    fn encodes_every_padding_length() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(b"f"), "Zg==");
        assert_eq!(encode(b"fo"), "Zm8=");
        assert_eq!(encode(b"foo"), "Zm9v");
        assert_eq!(encode(b"foob"), "Zm9vYg==");
    }
}
