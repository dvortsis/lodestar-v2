//! How a server may ask for the sign-in when the connection has no TLS.
//!
//! With TLS the certificate says who the server is. Without it, only
//! SCRAM-SHA-256 does: the password itself is never sent, and the server
//! has to show that it knows it too, which `tokio-postgres` checks. So
//! [`SignIn`] reads the server's authentication messages before the client
//! does, and lets through one SCRAM exchange and nothing else. A server
//! that asks for no sign-in is accepted only when no password is set.

use std::fmt;

/// The fewest SCRAM rounds accepted: PostgreSQL's default, and the least
/// RFC 7677 allows.
pub const MIN_ROUNDS: u32 = 4_096;
/// The most SCRAM rounds computed, so a server can't keep the program busy:
/// the most `tokio-postgres` computes.
pub const MAX_ROUNDS: u32 = 100_000;
/// The longest authentication message read. A real one is under 200 bytes.
const MAX_MESSAGE: usize = 4_096;

/// Why a sign-in without TLS was refused. The password was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInRefusal {
    /// The server asks for the password in clear text.
    ClearText,
    /// The server asks for an MD5 hash of the password.
    Md5,
    /// Another way of signing in, or messages out of SCRAM's order.
    Other,
    /// A password is set and the server didn't ask for it.
    NotAsked,
    /// Fewer than [`MIN_ROUNDS`] or more than [`MAX_ROUNDS`].
    Rounds,
    /// The server didn't show that it knows the password.
    Unproved,
}

/// How to have PostgreSQL ask for SCRAM.
macro_rules! ways_out {
    () => {
        "Change the server to SCRAM: set password_encryption to scram-sha-256, set this user's \
         password again, and use scram-sha-256 for it in pg_hba.conf"
    };
}

impl SignInRefusal {
    /// The other way out, for a program that can use TLS instead: the
    /// restore checker can't. Nothing where TLS wouldn't change it.
    pub fn or_with_tls(self) -> &'static str {
        match self {
            SignInRefusal::ClearText | SignInRefusal::Md5 | SignInRefusal::Other => {
                ". Or connect with TLS, without --allow-plaintext-loopback"
            }
            SignInRefusal::NotAsked | SignInRefusal::Rounds | SignInRefusal::Unproved => "",
        }
    }
}

impl fmt::Display for SignInRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SignInRefusal::ClearText => concat!(
                "without TLS, Lodestar signs in only with SCRAM, and this server asks for the \
                 password in clear text, so it wasn't sent. ",
                ways_out!()
            ),
            SignInRefusal::Md5 => concat!(
                "without TLS, Lodestar signs in only with SCRAM, and this server asks for MD5, so \
                 nothing made from the password was sent. PostgreSQL 13 and older store passwords \
                 as MD5 unless told otherwise. ",
                ways_out!()
            ),
            SignInRefusal::Other => concat!(
                "without TLS, Lodestar signs in only with SCRAM, and this server asks for another \
                 kind of sign-in. ",
                ways_out!()
            ),
            SignInRefusal::NotAsked => {
                "a password is set, but the server didn't ask for it, so Lodestar can't tell that \
                 it's the right server. If the server is meant to need no password, leave the \
                 password out. Otherwise check the address and the server's pg_hba.conf"
            }
            SignInRefusal::Rounds => {
                "the server asks for fewer SCRAM iterations than 4,096, or for more than \
                 100,000. Set scram_iterations on the server to a number between them, and set \
                 this user's password again"
            }
            SignInRefusal::Unproved => {
                "the server didn't show that it knows the password, so it may not be your \
                 database. Check the address and the port, and what is running there"
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Start,
    /// SCRAM was offered: its first server message comes next.
    First,
    /// Its last server message comes next.
    Final,
    /// Only the server's "signed in" is left.
    Accept,
    Done,
}

/// Follows the server's authentication messages ([`TAG`](SignIn::TAG)).
#[derive(Debug)]
pub(super) struct SignIn {
    step: Step,
    password: bool,
    message: Vec<u8>,
}

impl SignIn {
    /// The tag of an authentication message.
    pub(super) const TAG: u8 = b'R';

    /// `password`: whether one is set for this connection.
    pub(super) fn new(password: bool) -> SignIn {
        SignIn {
            step: Step::Start,
            password,
            message: Vec::new(),
        }
    }

    /// Part of a message's body.
    pub(super) fn part(&mut self, bytes: &[u8]) -> Result<(), SignInRefusal> {
        if self.message.len() + bytes.len() > MAX_MESSAGE {
            return Err(SignInRefusal::Other);
        }
        self.message.extend_from_slice(bytes);
        Ok(())
    }

    /// The end of a message: judges it.
    pub(super) fn end(&mut self) -> Result<(), SignInRefusal> {
        let message = std::mem::take(&mut self.message);
        let Some((kind, data)) = message.split_first_chunk::<4>() else {
            return Err(SignInRefusal::Other);
        };
        self.step = match (self.step, u32::from_be_bytes(*kind)) {
            (Step::Start, 0) if self.password => return Err(SignInRefusal::NotAsked),
            (Step::Start | Step::Accept, 0) => Step::Done,
            (Step::Start, 10) if data.split(|b| *b == 0).any(|m| m == b"SCRAM-SHA-256") => {
                Step::First
            }
            (Step::First, 11) => match rounds(data) {
                Some(MIN_ROUNDS..=MAX_ROUNDS) => Step::Final,
                Some(_) => return Err(SignInRefusal::Rounds),
                None => return Err(SignInRefusal::Other),
            },
            (Step::Final, 12) => Step::Accept,
            (_, 3) => return Err(SignInRefusal::ClearText),
            (_, 5) => return Err(SignInRefusal::Md5),
            _ => return Err(SignInRefusal::Other),
        };
        Ok(())
    }
}

/// The iteration count of SCRAM's first server message,
/// `r=<nonce>,s=<salt>,i=<count>`: exactly those three, in that order.
/// `u32::MAX` for a count too long to read.
fn rounds(data: &[u8]) -> Option<u32> {
    let mut fields = data.split(|b| *b == b',');
    let (r, s, i) = (fields.next()?, fields.next()?, fields.next()?);
    if fields.next().is_some() || !r.starts_with(b"r=") || !s.starts_with(b"s=") {
        return None;
    }
    let count = std::str::from_utf8(i.strip_prefix(b"i=")?).ok()?;
    if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(count.parse().unwrap_or(u32::MAX))
}
