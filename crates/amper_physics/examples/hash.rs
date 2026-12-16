use amper_physics::{World, rapier::prelude::*};
include!("../tests/stack.inc");
use amper_physics::character::Character;
include!("../tests/stairs.inc");
fn main() {
    verify();
    println!("stairs hash {:016x}", stairs_hash());
}
