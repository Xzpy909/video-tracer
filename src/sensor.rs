//! How the colors lie on a camera's sensor, for video that has its samples as they are.

/// What a place on the sensor of a camera sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SensorColor {
    /// Red light.
    Red,
    /// Green light.
    Green,
    /// Blue light.
    Blue,
}

/// The colors of the first two columns in the first two rows of a sensor. The others repeat them.
/// This is also called a Bayer pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SensorPattern {
    /// Red and green, and green and blue below.
    Rggb,
    /// Blue and green, and green and red below.
    Bggr,
    /// Green and red, and blue and green below.
    Grbg,
    /// Green and blue, and red and green below.
    Gbrg,
}

impl SensorPattern {
    /// What a place sees.
    pub fn color_at(self, x: usize, y: usize) -> SensorColor {
        use SensorColor::{Blue, Green, Red};
        let colors = match self {
            SensorPattern::Rggb => [Red, Green, Green, Blue],
            SensorPattern::Bggr => [Blue, Green, Green, Red],
            SensorPattern::Grbg => [Green, Red, Blue, Green],
            SensorPattern::Gbrg => [Green, Blue, Red, Green],
        };
        colors[y % 2 * 2 + x % 2]
    }
}
