use crate::types::{Color, GodotHandle, Vector3};

/// Free function: validate an opaque handle.
pub fn godot_handle_is_valid(handle: GodotHandle) -> bool {
    handle.0 > 0
}

/// Free function: create a deterministic handle from a small id.
/// This is a placeholder until the GDExtension FFI is connected.
pub fn godot_handle_from_id(id: i64) -> GodotHandle {
    GodotHandle(id.max(0))
}

/// Free function: add two vectors.
pub fn vector3_add(a: Vector3, b: Vector3) -> Vector3 {
    Vector3 {
        x: a.x + b.x,
        y: a.y + b.y,
        z: a.z + b.z,
    }
}

/// Free function: scale a vector.
pub fn vector3_scale(v: Vector3, scale: f64) -> Vector3 {
    Vector3 {
        x: v.x * scale,
        y: v.y * scale,
        z: v.z * scale,
    }
}

/// Free function: blend two colors.
pub fn color_blend(a: Color, b: Color, t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color {
        r: a.r * (1.0 - t) + b.r * t,
        g: a.g * (1.0 - t) + b.g * t,
        b: a.b * (1.0 - t) + b.b * t,
        a: a.a * (1.0 - t) + b.a * t,
    }
}