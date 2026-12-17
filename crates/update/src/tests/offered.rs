//! 1.0 offers Stable and Beta only (`docs/owner-decisions.md` §2.113,
//! item 3): the public entry points refuse Nightly, even for a manifest
//! the nightly key genuinely signed. The nightly chain rules themselves
//! stay for 1.1 and pass through the crate-internal entry points.

use semver::Version;

use super::*;
use crate::testing::envelope;
use crate::verify::{check_any, overlay_any};
use crate::{Error, Notice, Role, Sha256, Target, TrustState, check, overlay};

#[test]
fn only_stable_and_beta_are_offered() {
    assert_eq!(Channel::OFFERED, [Channel::Stable, Channel::Beta]);
    assert!(Channel::Stable.offered());
    assert!(Channel::Beta.offered());
    assert!(!Channel::Nightly.offered());
    assert_eq!(Error::ChannelNotOffered.code(), "channel_not_offered");
    assert_eq!(
        Error::ChannelNotOffered.notice(),
        Some(Notice::ChannelUnavailable)
    );
}

#[test]
fn check_refuses_a_genuine_nightly_manifest() {
    let t = trust();
    let emb = t.embedded(vec![]);
    let env = envelope(
        &signed_manifest(&t.nightly, Channel::Nightly, T, "0.5.3"),
        None,
    );
    let state = TrustState::default();
    // The same envelope verifies through the chain rules kept for 1.1…
    assert!(check_any(&env, Channel::Nightly, T + 100, &emb, &state).is_ok());
    // …but the public entry point refuses the channel before looking.
    assert_eq!(
        check(&env, Channel::Nightly, T + 100, &emb, &state),
        Err(Error::ChannelNotOffered)
    );
    // Not even parsed: garbage is refused the same way.
    assert_eq!(
        check(b"not an envelope", Channel::Nightly, T, &emb, &state),
        Err(Error::ChannelNotOffered)
    );
}

#[test]
fn an_offered_channel_never_accepts_a_nightly_manifest() {
    let t = trust();
    let emb = t.embedded(vec![]);
    let env = envelope(
        &signed_manifest(&t.nightly, Channel::Nightly, T, "0.5.3"),
        None,
    );
    for channel in Channel::OFFERED {
        let got = check(&env, channel, T + 100, &emb, &TrustState::default());
        assert!(
            matches!(got, Err(Error::UnknownKey | Error::WrongChannel)),
            "{channel:?}: {got:?}"
        );
    }
}

#[test]
fn overlay_refuses_a_nightly_overlay() {
    let t = trust();
    let emb = t.embedded(vec![]);
    let (body, m) = manifest_with(&t.nightly, Channel::Nightly, T, |_| {});
    let v = Version::new(0, 5, 3);
    let target = Target::X86_64LinuxMusl;
    let len = BINARY.len() as u64;
    let sha = Sha256::of(BINARY);
    // Kept for 1.1: the nightly key verifies its own overlay.
    let kept = overlay_any(&body, &m.minisig, sha, len, &v, target, &emb).unwrap();
    assert_eq!(kept.channel, Channel::Nightly);
    // 1.0 never tries the nightly key, so the signer is unknown.
    assert_eq!(
        overlay(&body, &m.minisig, sha, len, &v, target, &emb),
        Err(Error::UnknownKey)
    );
    // A release-signed manifest that names Nightly is refused for its
    // channel, before the chain or the role is consulted.
    let (body, m) = manifest_with(&t.release, Channel::Nightly, T, |_| {});
    assert_eq!(
        overlay(&body, &m.minisig, sha, len, &v, target, &emb),
        Err(Error::ChannelNotOffered)
    );
    // Stable and Beta overlays still start.
    for channel in Channel::OFFERED {
        let (body, m) = manifest_with(&t.release, channel, T, |_| {});
        let ov = overlay(&body, &m.minisig, sha, len, &v, target, &emb).unwrap();
        assert_eq!(ov.channel, channel);
    }
}

#[test]
fn a_nightly_key_introduced_by_statement_is_never_tried_by_overlay() {
    let t = trust();
    let emb = crate::Embedded {
        nightly: None,
        ..t.embedded(vec![])
    };
    let k8 = TestKey::new(8);
    let intro = crate::testing::statement(&t.recovery, 1, Role::Nightly, &k8.public(), T - 50);
    let (body, m) = manifest_with(&k8, Channel::Nightly, T, |m| {
        with_statements(m, std::slice::from_ref(&intro))
    });
    let v = Version::new(0, 5, 3);
    let target = Target::X86_64LinuxMusl;
    let len = BINARY.len() as u64;
    let sha = Sha256::of(BINARY);
    assert!(overlay_any(&body, &m.minisig, sha, len, &v, target, &emb).is_ok());
    assert_eq!(
        overlay(&body, &m.minisig, sha, len, &v, target, &emb),
        Err(Error::UnknownKey)
    );
}
