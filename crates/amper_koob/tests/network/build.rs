//! Makes the types in Rust, and the code that they belong to, a part of the test.
fn main() {
    amper_koob_build::network("packets", &["Packet"]);
    amper_koob_build::network("single", &["Sample"]);
    amper_koob_build::Network::new("bound", &["Order", "Word"])
        .bind(
            "Order",
            "crate::Whole",
            &[("moveX", "held.by.x"), ("aim", "held.aim")],
        )
        .nested("Order", "held", "crate::Held")
        .nested("Order", "held.by", "crate::By")
        .build();
    amper_koob_build::Network::new("rules", &["Move"])
        .rules()
        .build();
}
