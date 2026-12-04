#[scarf::bridge]
pub mod secondary {
    #[scarf(export)]
    pub fn ping(x: u32) -> u32 {
        x + 1
    }
}
