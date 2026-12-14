//! Invite codes: `tolo1.<peer>.<id>.<token>[.<hint>]` (DESIGN.md, *Invite code*).

use anyhow::{bail, ensure, Context, Result};
use data_encoding::BASE64URL_NOPAD;

pub const LINK_BASE: &str = "https://free-network.github.io/tolo/#";
const PREFIX: &str = "tolo1";
const BASE58: &str = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

pub type Token = [u8; 16];
/// Names the invite's protocol; random, unrelated to the token, since every peer connected to
/// the sender sees its protocols.
pub type Id = [u8; 8];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub peer: String,
    pub id: Id,
    pub token: Token,
    pub hint: Option<String>,
}

impl Invite {
    pub fn link(&self) -> String {
        format!("{LINK_BASE}{self}")
    }

    /// Accepts the bare code or a link with the code as its fragment.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let code = text.rsplit_once('#').map_or(text, |(_, fragment)| fragment);
        let mut parts = code.splitn(5, '.');
        ensure!(parts.next() == Some(PREFIX), "not a tolo invite (it starts with `{PREFIX}.`)");
        let peer = parts.next().filter(|p| !p.is_empty() && p.chars().all(|c| BASE58.contains(c)));
        let peer = peer.context("the invite's peer id is malformed")?.to_owned();
        let id = parts.next().context("the invite has no id")?;
        let id = BASE64URL_NOPAD.decode(id.as_bytes()).ok().and_then(|t| Id::try_from(t).ok());
        let id = id.context("the invite's id is malformed")?;
        let token = parts.next().context("the invite has no token")?;
        let token = BASE64URL_NOPAD.decode(token.as_bytes()).ok().and_then(|t| Token::try_from(t).ok());
        let token = token.context("the invite's token is malformed")?;
        let hint = match parts.next() {
            Some(h) if h.starts_with("rtc1.") => Some(h.to_owned()),
            Some(_) => bail!("the invite's hint is malformed"),
            None => None,
        };
        Ok(Self { peer, id, token, hint })
    }
}

impl std::fmt::Display for Invite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{PREFIX}.{}.{}.{}", self.peer, BASE64URL_NOPAD.encode(&self.id), BASE64URL_NOPAD.encode(&self.token))?;
        match &self.hint {
            Some(hint) => write!(f, ".{hint}"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: &str = "12D3KooWLu2oJ8pTqZ7bH1o9xVd3sRk5mFgYcNwQe6aPiT4uXzBn";

    #[test]
    fn round_trips() {
        for hint in [None, Some("rtc1.CiQIARIg.with.dots".to_owned())] {
            let invite = Invite { peer: PEER.into(), id: [3; 8], token: [7; 16], hint };
            assert_eq!(Invite::parse(&invite.to_string()).unwrap(), invite);
            assert_eq!(Invite::parse(&invite.link()).unwrap(), invite);
            assert_eq!(Invite::parse(&format!("  {}\n", invite)).unwrap(), invite);
        }
        assert!(Invite { peer: PEER.into(), id: [0; 8], token: [0; 16], hint: None }.to_string().len() < 100);
    }

    #[test]
    fn rejects_garbage() {
        let id = BASE64URL_NOPAD.encode(&[2; 8]);
        let token = BASE64URL_NOPAD.encode(&[1; 16]);
        for bad in [
            "".to_owned(),
            format!("tolo2.{PEER}.{id}.{token}"),
            format!("tolo1.{PEER}"),
            format!("tolo1.{PEER}.{token}"),
            format!("tolo1.0OIl.{id}.{token}"),
            format!("tolo1.{PEER}.{}.{token}", BASE64URL_NOPAD.encode(&[2; 7])),
            format!("tolo1.{PEER}.{id}.{}", BASE64URL_NOPAD.encode(&[1; 15])),
            format!("tolo1.{PEER}.{id}.{token}.notahint"),
        ] {
            assert!(Invite::parse(&bad).is_err(), "{bad}");
        }
    }
}
