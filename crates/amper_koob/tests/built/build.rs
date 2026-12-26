//! Makes the rules and the other code a part of the test.
fn main() {
    amper_koob_build::rules("rules");
    amper_koob_build::code("faults");
    amper_koob_build::rules("stress");
}
