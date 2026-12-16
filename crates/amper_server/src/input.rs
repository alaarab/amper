use amper_derive::Delta;
#[derive(Default, Clone, Copy, Delta)]
pub struct Input {
    #[delta(bits = 3)]
    pub direction: i8,
}

#[derive(Default, Clone, Delta)]
pub struct Positions {
    #[delta(bits = 16)]
    pub left: i16,
    #[delta(bits = 16)]
    pub right: i16,
}
