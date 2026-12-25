use std::fmt;

use lodestar_bencode::DecodeError;

/// Why an info dictionary or `.torrent` was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Input larger than the configured cap (recorded as "oversize" upstream).
    TooLarge {
        size: usize,
        limit: usize,
    },
    Bencode(DecodeError),
    MissingField(&'static str),
    WrongType {
        field: &'static str,
        expected: &'static str,
    },
    Invalid {
        field: &'static str,
        reason: &'static str,
    },
    LimitExceeded {
        what: &'static str,
        limit: usize,
    },
    UnsupportedMetaVersion(i64),
}

impl Error {
    /// Whether this refuses the input for its size, to be recorded as
    /// oversize rather than invalid: its bytes, its decode's or parse's
    /// memory, its item count, or its file count. Name and path lengths, and malformed
    /// input, are not.
    pub fn is_oversize(&self) -> bool {
        match self {
            Error::TooLarge { .. } => true,
            Error::Bencode(e) => matches!(
                e.kind,
                lodestar_bencode::ErrorKind::MemoryLimit | lodestar_bencode::ErrorKind::ItemLimit
            ),
            Error::LimitExceeded { what, .. } => matches!(*what, "file count" | "parse memory"),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::TooLarge { size, limit } => {
                write!(f, "metainfo is {size} bytes, over the {limit}-byte limit")
            }
            Error::Bencode(e) => e.fmt(f),
            Error::MissingField(field) => write!(f, "missing field {field:?}"),
            Error::WrongType { field, expected } => {
                write!(f, "field {field:?} should be a {expected}")
            }
            Error::Invalid { field, reason } => write!(f, "invalid {field:?}: {reason}"),
            Error::LimitExceeded { what, limit } => {
                write!(f, "{what} exceeds the limit of {limit}")
            }
            Error::UnsupportedMetaVersion(v) => write!(f, "unsupported meta version {v}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Bencode(e) => Some(e),
            _ => None,
        }
    }
}

impl From<DecodeError> for Error {
    fn from(e: DecodeError) -> Self {
        Error::Bencode(e)
    }
}

/// A non-fatal anomaly found while parsing. Each kind is reported once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Warning {
    /// `pieces` doesn't match `ceil(total size / piece length)`.
    PieceCountMismatch { expected: u64, actual: u64 },
    /// A path segment is empty, `.`, `..`, or contains `/`, `\` or NUL.
    SuspiciousPath,
    /// A per-file `md5sum`/`sha1`/`ed2k` value was malformed and ignored.
    BadFileHash,
    /// A v2 file entry lacks a well-formed `pieces root`, or the tree has
    /// empty directories.
    MalformedV2,
    /// Unknown info keys were larger than the cap and were not kept.
    ExtrasDropped { size: usize },
}

#[cfg(test)]
mod tests {
    use crate::{Info, Limits, ParseOptions};

    fn files(n: usize, name: usize) -> Vec<u8> {
        let mut out = b"d5:filesl".to_vec();
        for i in 0..n {
            let id = i.to_string();
            out.extend_from_slice(
                format!("d6:lengthi1e4:pathl{}:{id}2:ab2:cdee", id.len()).as_bytes(),
            );
        }
        out.extend_from_slice(format!("e4:name{name}:").as_bytes());
        out.extend(std::iter::repeat_n(b'n', name));
        out.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        out.extend_from_slice(&[0; 20]);
        out.push(b'e');
        out
    }

    fn refused(raw: &[u8], limits: Limits) -> crate::Error {
        let opts = ParseOptions {
            limits,
            ..ParseOptions::default()
        };
        Info::parse_with(raw, &opts).expect_err("refused")
    }

    #[test]
    fn size_refusals_are_oversize_and_the_rest_not() {
        let raw = files(4, 8);
        let base = Limits::DEFAULT;
        assert!(Info::parse(&raw).is_ok());
        let oversize = [
            Limits {
                max_info_bytes: raw.len() - 1,
                ..base
            },
            Limits {
                max_decoded_bytes: 64,
                ..base
            },
            Limits {
                max_items: 10,
                ..base
            },
            Limits {
                max_files: 3,
                ..base
            },
            // Enough for the decoded tree, not for the list beside it.
            Limits {
                max_parse_bytes: 2_000,
                ..base
            },
        ];
        for limits in oversize {
            let e = refused(&raw, limits);
            assert!(e.is_oversize(), "{e:?}");
        }
        let not = [
            Limits {
                max_name_bytes: 7,
                ..base
            },
            Limits {
                max_path_bytes: 3,
                ..base
            },
            Limits {
                max_path_depth: 1,
                ..base
            },
        ];
        for limits in not {
            let e = refused(&raw, limits);
            assert!(!e.is_oversize(), "{e:?}");
        }
        for malformed in [&b"d4:name"[..], b"le", b"d4:name1:ne"] {
            assert!(!Info::parse(malformed).unwrap_err().is_oversize());
        }
    }
}
