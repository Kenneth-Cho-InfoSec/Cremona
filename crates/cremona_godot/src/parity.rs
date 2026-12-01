use crate::functional::*;
use crate::types::{Color, GodotHandle, Vector3};

/// Independent Rust reference implementation for handle validation.
fn rust_handle_is_valid(handle: GodotHandle) -> bool {
    handle.0 > 0
}

/// Independent Rust reference implementation for handle construction.
fn rust_handle_from_id(id: i64) -> GodotHandle {
    GodotHandle(if id < 0 { 0 } else { id })
}

/// Independent Rust reference implementation for vector addition.
fn rust_vector3_add(a: Vector3, b: Vector3) -> Vector3 {
    Vector3 {
        x: a.x + b.x,
        y: a.y + b.y,
        z: a.z + b.z,
    }
}

/// Independent Rust reference implementation for vector scaling.
fn rust_vector3_scale(v: Vector3, scale: f64) -> Vector3 {
    Vector3 {
        x: v.x * scale,
        y: v.y * scale,
        z: v.z * scale,
    }
}

/// Independent Rust reference implementation for color blending.
fn rust_color_blend(a: Color, b: Color, t: f64) -> Color {
    let t = if t < 0.0 {
        0.0
    } else if t > 1.0 {
        1.0
    } else {
        t
    };
    Color {
        r: a.r * (1.0 - t) + b.r * t,
        g: a.g * (1.0 - t) + b.g * t,
        b: a.b * (1.0 - t) + b.b * t,
        a: a.a * (1.0 - t) + b.a * t,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Color, GodotHandle, Vector3};

    #[test]
    fn handle_validation_matches_rust() {
        for id in [-2, -1, 0, 1, 2, 10] {
            let handle = GodotHandle(id);
            assert_eq!(godot_handle_is_valid(handle), rust_handle_is_valid(handle));
        }
    }

    #[test]
    fn handle_construction_matches_rust() {
        for id in [-5, -1, 0, 1, 42] {
            assert_eq!(godot_handle_from_id(id), rust_handle_from_id(id));
        }
    }

    #[test]
    fn vector_addition_matches_rust() {
        let cases = [
            (Vector3 { x: 1.0, y: 2.0, z: 3.0 }, Vector3 { x: 4.0, y: 5.0, z: 6.0 }),
            (Vector3 { x: -1.0, y: 0.0, z: 2.5 }, Vector3 { x: 3.0, y: -2.0, z: 0.5 }),
        ];
        for (a, b) in cases {
            assert_eq!(vector3_add(a, b), rust_vector3_add(a, b));
        }
    }

    #[test]
    fn vector_scaling_matches_rust() {
        let v = Vector3 { x: 1.0, y: 2.0, z: 3.0 };
        for scale in [0.0, 0.5, 1.0, 2.0, -1.0] {
            assert_eq!(vector3_scale(v, scale), rust_vector3_scale(v, scale));
        }
    }

    #[test]
    fn color_blending_matches_rust() {
        let a = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        let b = Color { r: 0.0, g: 0.0, b: 1.0, a: 0.5 };
        for t in [-0.5, 0.0, 0.25, 0.5, 0.75, 1.0, 1.5] {
            assert_eq!(color_blend(a, b, t), rust_color_blend(a, b, t));
        }
    }
}