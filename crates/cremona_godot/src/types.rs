/// Opaque Godot object handle. Godot objects are never exposed as Rust objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GodotHandle(pub i64);

/// Plain vector type with public fields. No methods are defined on it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vector3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// Plain color type with public fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}