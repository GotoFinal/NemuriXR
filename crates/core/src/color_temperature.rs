//! Display color temperature (Kelvin) → RGB display gains, ported from
//! OyasumiVR (`src-shared-rust/src/color_temperature.rs`) so a given Kelvin
//! looks the same in both apps: Tanner Helland's algorithm, clamped to
//! 1000–10000 K, with 6600 K = neutral (all gains exactly 1).
//! <https://tannerhelland.com/2012/09/18/convert-temperature-rgb-algorithm-code.html>
//!
//! The NemuriXR Monado build applies the gains in its compositor
//! (`mnd_root_set_display_color_gain`, each channel 0..1).

pub const MIN_KELVIN: u32 = 1000;
pub const MAX_KELVIN: u32 = 10000;
/// The temperature whose gains are all 1 (no tint).
pub const NEUTRAL_KELVIN: u32 = 6600;

/// `kelvin` limited to the supported 1000–10000 K.
pub fn clamp_kelvin(kelvin: u32) -> u32 {
    kelvin.clamp(MIN_KELVIN, MAX_KELVIN)
}

/// The red, green and blue gains from 0 to 1. The temperature is clamped to
/// 1000–10000 K.
pub fn kelvin_to_gains(kelvin: u32) -> [f64; 3] {
    let temperature = clamp_kelvin(kelvin) as f64 / 100.0;
    let red = if temperature <= 66.0 {
        255.0
    } else {
        let red = temperature - 60.0;
        let red = 329.698727446 * red.powf(-0.1332047592);
        red.clamp(0.0, 255.0)
    } / 255.0;
    let green = if temperature <= 66.0 {
        let green = temperature;
        let green = 99.4708025861 * green.ln() - 161.1195681661;
        green.clamp(0.0, 255.0)
    } else {
        let green = temperature - 60.0;
        let green = 288.1221695283 * green.powf(-0.0755148492);
        green.clamp(0.0, 255.0)
    } / 255.0;
    let blue = if temperature >= 66.0 {
        255.0
    } else if temperature <= 19.0 {
        0.0
    } else {
        let blue = temperature - 10.0;
        let blue = 138.5177312231 * blue.ln() - 305.0447927307;
        blue.clamp(0.0, 255.0)
    } / 255.0;
    [red, green, blue]
}

/// The gains as the compositor takes them.
pub fn kelvin_to_f32_gains(kelvin: u32) -> [f32; 3] {
    kelvin_to_gains(kelvin).map(|gain| gain as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_is_exactly_one() {
        assert_eq!(kelvin_to_gains(NEUTRAL_KELVIN), [1.0, 1.0, 1.0]);
        assert_eq!(kelvin_to_f32_gains(NEUTRAL_KELVIN), [1.0, 1.0, 1.0]);
    }

    #[test]
    fn matches_oyasumivr() {
        // The values OyasumiVR's own tests pin.
        assert_eq!(kelvin_to_f32_gains(1000), [1.0, 0.2663546, 0.0]);
        assert_eq!(kelvin_to_f32_gains(3000), [1.0, 0.694903, 0.431048]);
        assert_eq!(kelvin_to_f32_gains(10000), [0.79099745, 0.8551793, 1.0]);
    }

    #[test]
    fn clamps_to_the_supported_range() {
        assert_eq!(kelvin_to_gains(0), kelvin_to_gains(MIN_KELVIN));
        assert_eq!(kelvin_to_gains(500), kelvin_to_gains(MIN_KELVIN));
        assert_eq!(kelvin_to_gains(20000), kelvin_to_gains(MAX_KELVIN));
        assert_eq!(kelvin_to_gains(u32::MAX), kelvin_to_gains(MAX_KELVIN));
        assert_eq!(clamp_kelvin(1), MIN_KELVIN);
        assert_eq!(clamp_kelvin(99_999), MAX_KELVIN);
        assert_eq!(clamp_kelvin(4200), 4200);
    }

    #[test]
    fn warmer_never_adds_blue_or_green() {
        // From neutral down to 1000 K red stays full while green and blue only
        // ever fall (blue strictly, until it bottoms out at 0 below ~1900 K).
        let mut prev = kelvin_to_gains(NEUTRAL_KELVIN);
        for k in (MIN_KELVIN..NEUTRAL_KELVIN).rev() {
            let g = kelvin_to_gains(k);
            assert_eq!(g[0], 1.0, "red at {k} K");
            assert!(g[1] <= prev[1], "green rose at {k} K");
            assert!(g[2] <= prev[2], "blue rose at {k} K");
            if prev[2] > 0.0 {
                assert!(g[2] < prev[2], "blue flat at {k} K");
            }
            prev = g;
        }
        assert_eq!(prev[2], 0.0);
    }

    #[test]
    fn every_gain_is_in_range() {
        for k in MIN_KELVIN..=MAX_KELVIN {
            for g in kelvin_to_gains(k) {
                assert!((0.0..=1.0).contains(&g), "{g} at {k} K");
            }
        }
    }
}
