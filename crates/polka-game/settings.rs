//! Launcher policy for the same options the native program reads.
//! Do not keep a second copy of the catalog in the launcher.
#[path = "../../native/crates/darner-game/src/settings.rs"]
mod native;
pub use native::*;

impl Setting {
    pub fn choice_index(&self, value: &str) -> Option<usize> {
        self.choices.iter().position(|c| c.text.eq_ignore_ascii_case(value)).or_else(|| {
            let number = value.parse::<f64>().ok()?;
            self.choices.iter().position(|c| (c.value - number).abs() < 1e-4)
        })
    }

    pub fn is_default_value(&self, value: &str) -> bool {
        value.eq_ignore_ascii_case("default")
            || (self.target == Target::UpscalerScale && value.eq_ignore_ascii_case("auto"))
    }

    pub fn in_profiles(&self) -> bool {
        !self.key.starts_with("controller_")
    }
}
