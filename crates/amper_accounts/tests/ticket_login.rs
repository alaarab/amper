//! A ticket's sign-in: the same for one signed-in session, different for every other.
#![cfg(all(feature = "server", not(target_arch = "wasm32")))]
use amper_accounts::{
    Token,
    ticket::{Player, Signer, TicketError, Verifier},
};

#[test]
fn a_ticket_names_the_sign_in_that_asked_for_it() -> Result<(), TicketError> {
    let signer = Signer::new("sample".into(), &[7; 32])?;
    let verifier = Verifier::new(signer.keys());
    let player = || Player {
        account: 42,
        username: "River".into(),
        guest: false,
    };
    let login = |session: u8, game: &str| {
        let token = Token::from_bytes([session; 32]);
        let ticket = signer.sign_login(player(), game, 100, &token)?;
        assert_eq!(verifier.verify(&ticket, game, 100)?, player());
        let (who, login) = verifier.verify_login(&ticket, game, 100)?;
        assert_eq!(who, player());
        Ok::<_, TicketError>(login.expect("signed for a session"))
    };
    let here = login(1, "demo")?;
    assert_eq!(
        login(1, "demo")?,
        here,
        "a later ticket of the same session"
    );
    assert_ne!(login(2, "demo")?, here, "another device");
    assert_ne!(login(1, "other")?, here, "another game");
    let unnamed = signer.sign(player(), "demo", 100)?;
    assert_eq!(verifier.verify_login(&unnamed, "demo", 100)?.1, None);
    Ok(())
}
