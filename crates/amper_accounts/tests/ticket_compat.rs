//! Keep the public ticket wire format stable across signing library upgrades.
use amper_accounts::ticket::{Player, TicketError, Verifier};

fn player() -> Player {
    Player {
        account: 42,
        username: "Windrider".into(),
        guest: false,
    }
}

#[test]
fn verify_independently_signed_v1_ticket() {
    // Signed with an independent Ed25519 implementation over the ASCII prefix.
    let key = [
        3, 161, 7, 191, 243, 206, 16, 190, 29, 112, 221, 24, 231, 75, 192, 153, 103, 228, 214, 48,
        155, 165, 13, 95, 29, 220, 134, 100, 18, 85, 49, 184,
    ];
    let ticket = "apt1.sample.eyJhY2NvdW50Ijo0MiwidXNlcm5hbWUiOiJXaW5kcmlkZXIiLCJndWVzdCI6ZmFsc2UsImdhbWUiOiJkZW1vIiwiaXNzdWVkIjoxMDAsImV4cGlyZXMiOjQwMCwibm9uY2UiOlswLDEsMiwzLDQsNSw2LDcsOCw5LDEwLDExLDEyLDEzLDE0LDE1XX0.6QpUOPZUQ8YLc4YGEsW9kz0MlYq9eFu-qFmVU9Qpoi_ja8lUf6xbqp0EKum1Epy9qdflaKyrz7hBRZJpqwhZAQ";
    let verifier = Verifier::new([("sample".into(), key)].into());
    assert_eq!(verifier.verify(ticket, "demo", 100), Ok(player()));
    assert_eq!(
        verifier.verify(ticket, "demo", 400),
        Err(TicketError::Expired)
    );
}

#[cfg(all(feature = "server", not(target_arch = "wasm32")))]
#[test]
fn signed_ticket_round_trip() -> Result<(), TicketError> {
    let signer = amper_accounts::ticket::Signer::new("sample".into(), &[7; 32])?;
    let ticket = signer.sign(player(), "demo", 100)?;
    let verifier = Verifier::new(signer.keys());
    assert_eq!(verifier.verify(&ticket, "demo", 100)?, player());
    Ok(())
}
