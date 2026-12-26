//! Makes the rules a part of the game.
fn main() {
    amper_koob_build::Network::new("rules", &["Actor", "Command"])
        .bind("Actor", "crate::practice::rules::Checkpoint", &[])
        .bind(
            "Command",
            "crate::practice::rules::Command",
            &[
                ("moveX", "held.move_x"),
                ("moveZ", "held.move_z"),
                ("aimX", "held.aim_x"),
                ("aimZ", "held.aim_z"),
            ],
        )
        .build();

    amper_koob_build::network("tests/packets", &["Packet"]);
    amper_koob_build::network("tests/single", &["Sample"]);
}
