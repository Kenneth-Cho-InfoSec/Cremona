//! Functional, non-OOP support modules for Godot domains.
//!
//! Every public API is a free function over plain data. No methods, classes,
//! inheritance, or virtual dispatch are used.

pub mod core {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum VariantTag {
        Nil,
        Bool,
        Int,
        Float,
        String,
    }

    #[derive(Clone, Debug, PartialEq)]
    pub struct Variant {
        pub tag: VariantTag,
        pub int_value: i64,
        pub float_value: f64,
        pub string_value: String,
    }

    pub fn variant_nil() -> Variant {
        Variant {
            tag: VariantTag::Nil,
            int_value: 0,
            float_value: 0.0,
            string_value: String::new(),
        }
    }

    pub fn variant_from_int(value: i64) -> Variant {
        Variant {
            tag: VariantTag::Int,
            int_value: value,
            float_value: value as f64,
            string_value: value.to_string(),
        }
    }

    pub fn variant_from_float(value: f64) -> Variant {
        Variant {
            tag: VariantTag::Float,
            int_value: value as i64,
            float_value: value,
            string_value: value.to_string(),
        }
    }

    pub fn variant_from_string(value: String) -> Variant {
        Variant {
            tag: VariantTag::String,
            int_value: 0,
            float_value: 0.0,
            string_value: value,
        }
    }

    pub fn variant_tag(variant: &Variant) -> VariantTag {
        variant.tag
    }

    pub fn variant_as_int(variant: &Variant) -> i64 {
        match variant.tag {
            VariantTag::Int => variant.int_value,
            VariantTag::Float => variant.float_value as i64,
            VariantTag::Bool => variant.int_value,
            _ => 0,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn rust_variant_from_int(value: i64) -> Variant {
            Variant {
                tag: VariantTag::Int,
                int_value: value,
                float_value: value as f64,
                string_value: value.to_string(),
            }
        }

        #[test]
        fn variant_int_matches_rust() {
            for value in [-3, -1, 0, 1, 42] {
                assert_eq!(variant_from_int(value), rust_variant_from_int(value));
            }
        }

        #[test]
        fn variant_tag_matches_construction() {
            assert_eq!(variant_tag(&variant_from_int(7)), VariantTag::Int);
            assert_eq!(variant_tag(&variant_nil()), VariantTag::Nil);
        }
    }
}

pub mod builtins {
    pub fn string_length(value: &str) -> usize {
        value.chars().count()
    }

    pub fn string_concat(left: &str, right: &str) -> String {
        let mut result = String::with_capacity(left.len() + right.len());
        result.push_str(left);
        result.push_str(right);
        result
    }

    pub fn string_contains(haystack: &str, needle: &str) -> bool {
        haystack.contains(needle)
    }

    pub fn string_to_ascii_lower(value: &str) -> String {
        value.chars().map(|c| c.to_ascii_lowercase()).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn rust_string_length(value: &str) -> usize {
            value.chars().count()
        }

        #[test]
        fn string_length_matches_rust() {
            for value in ["", "abc", "café", "Godot"] {
                assert_eq!(string_length(value), rust_string_length(value));
            }
        }

        #[test]
        fn string_concat_and_contains_work() {
            assert_eq!(string_concat("God", "ot"), "Godot");
            assert!(string_contains("Godot", "do"));
            assert!(!string_contains("Godot", "rust"));
        }
    }
}

pub mod registration {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct PropertyDef {
        pub name: String,
        pub type_tag: i64,
        pub default_int: i64,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct MethodDef {
        pub name: String,
        pub arity: usize,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct SignalDef {
        pub name: String,
        pub arity: usize,
    }

    pub fn property_def(name: String, type_tag: i64, default_int: i64) -> PropertyDef {
        PropertyDef {
            name,
            type_tag,
            default_int,
        }
    }

    pub fn method_def(name: String, arity: usize) -> MethodDef {
        MethodDef { name, arity }
    }

    pub fn signal_def(name: String, arity: usize) -> SignalDef {
        SignalDef { name, arity }
    }

    pub fn is_valid_arity(arity: usize) -> bool {
        arity <= 255
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn registration_constructors_match_expected() {
            let property = property_def("health".to_string(), 2, 100);
            let method = method_def("take_damage".to_string(), 1);
            let signal = signal_def("died".to_string(), 0);

            assert_eq!(property.name, "health");
            assert_eq!(method.arity, 1);
            assert_eq!(signal.name, "died");
            assert!(is_valid_arity(255));
            assert!(!is_valid_arity(256));
        }
    }
}

pub mod lifecycle {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct LifecycleState {
        pub frame: u64,
        pub ready: bool,
        pub process_enabled: bool,
        pub physics_enabled: bool,
    }

    pub fn initial_lifecycle() -> LifecycleState {
        LifecycleState {
            frame: 0,
            ready: false,
            process_enabled: true,
            physics_enabled: true,
        }
    }

    pub fn mark_ready(state: LifecycleState) -> LifecycleState {
        LifecycleState {
            ready: true,
            ..state
        }
    }

    pub fn advance_frame(state: LifecycleState) -> LifecycleState {
        LifecycleState {
            frame: state.frame + 1,
            ..state
        }
    }

    pub fn set_process(state: LifecycleState, enabled: bool) -> LifecycleState {
        LifecycleState {
            process_enabled: enabled,
            ..state
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn lifecycle_transitions_are_deterministic() {
            let state = initial_lifecycle();
            let state = mark_ready(state);
            let state = advance_frame(state);
            let state = set_process(state, false);

            assert!(state.ready);
            assert_eq!(state.frame, 1);
            assert!(!state.process_enabled);
            assert!(state.physics_enabled);
        }
    }
}

pub mod resources {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ResourceRecord {
        pub id: i64,
        pub path: String,
        pub loaded: bool,
    }

    pub fn resource_record(id: i64, path: String, loaded: bool) -> ResourceRecord {
        ResourceRecord { id, path, loaded }
    }

    pub fn mark_loaded(record: ResourceRecord) -> ResourceRecord {
        ResourceRecord {
            loaded: true,
            ..record
        }
    }

    pub fn is_loaded(record: &ResourceRecord) -> bool {
        record.loaded
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn resource_loading_is_explicit() {
            let record = resource_record(7, "res://player.tscn".to_string(), false);
            assert!(!is_loaded(&record));
            let record = mark_loaded(record);
            assert!(is_loaded(&record));
            assert_eq!(record.id, 7);
        }
    }
}

pub mod rendering {
    use crate::types::Color;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct MaterialState {
        pub albedo: Color,
        pub metallic: f64,
        pub roughness: f64,
    }

    pub fn material_state(albedo: Color, metallic: f64, roughness: f64) -> MaterialState {
        MaterialState {
            albedo,
            metallic: metallic.clamp(0.0, 1.0),
            roughness: roughness.clamp(0.0, 1.0),
        }
    }

    pub fn set_material_color(state: MaterialState, color: Color) -> MaterialState {
        MaterialState {
            albedo: color,
            ..state
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::types::Color;

        #[test]
        fn material_state_clamps_values() {
            let white = Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            };
            let state = material_state(white, 2.0, -1.0);
            assert_eq!(state.metallic, 1.0);
            assert_eq!(state.roughness, 0.0);
        }
    }
}

pub mod physics {
    use crate::types::Vector3;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct BodyState {
        pub position: Vector3,
        pub velocity: Vector3,
        pub mass: f64,
    }

    pub fn body_state(position: Vector3, velocity: Vector3, mass: f64) -> BodyState {
        BodyState {
            position,
            velocity,
            mass: if mass <= 0.0 { 1.0 } else { mass },
        }
    }

    pub fn step_body(state: BodyState, acceleration: Vector3, dt: f64) -> BodyState {
        let dt = dt.max(0.0);
        let velocity = crate::functional::vector3_add(
            state.velocity,
            crate::functional::vector3_scale(acceleration, dt),
        );
        let position = crate::functional::vector3_add(
            state.position,
            crate::functional::vector3_scale(velocity, dt),
        );
        BodyState {
            position,
            velocity,
            mass: state.mass,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::types::Vector3 as TypeVector3;

        #[test]
        fn physics_step_is_deterministic() {
            let state = body_state(
                TypeVector3 { x: 0.0, y: 0.0, z: 0.0 },
                TypeVector3 { x: 1.0, y: 0.0, z: 0.0 },
                2.0,
            );
            let next = step_body(state, TypeVector3 { x: 0.0, y: 0.0, z: 0.0 }, 1.0);
            assert_eq!(next.position.x, 1.0);
            assert_eq!(next.velocity.x, 1.0);
        }
    }
}

pub mod animation {
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct AnimationState {
        pub time: f64,
        pub speed: f64,
        pub playing: bool,
    }

    pub fn animation_state(time: f64, speed: f64, playing: bool) -> AnimationState {
        AnimationState {
            time: time.max(0.0),
            speed: speed.max(0.0),
            playing,
        }
    }

    pub fn advance_animation(state: AnimationState, dt: f64) -> AnimationState {
        if !state.playing {
            return state;
        }
        AnimationState {
            time: state.time + state.speed * dt.max(0.0),
            ..state
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn animation_advances_only_when_playing() {
            let state = animation_state(0.0, 2.0, true);
            let next = advance_animation(state, 0.5);
            assert_eq!(next.time, 1.0);

            let paused = animation_state(1.0, 2.0, false);
            let same = advance_animation(paused, 0.5);
            assert_eq!(same.time, 1.0);
        }
    }
}

pub mod audio {
    #[derive(Clone, Debug, PartialEq)]
    pub struct AudioBus {
        pub name: String,
        pub volume: f64,
        pub muted: bool,
    }

    pub fn audio_bus(name: String, volume: f64, muted: bool) -> AudioBus {
        AudioBus {
            name,
            volume: volume.clamp(0.0, 1.0),
            muted,
        }
    }

    pub fn set_volume(bus: AudioBus, volume: f64) -> AudioBus {
        AudioBus {
            volume: volume.clamp(0.0, 1.0),
            ..bus
        }
    }

    pub fn effective_volume(bus: &AudioBus) -> f64 {
        if bus.muted {
            0.0
        } else {
            bus.volume
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn audio_volume_is_clamped_and_muted() {
            let bus = audio_bus("Master".to_string(), 2.0, false);
            assert_eq!(bus.volume, 1.0);
            let muted = audio_bus("Master".to_string(), 0.5, true);
            assert_eq!(effective_volume(&muted), 0.0);
        }
    }
}

pub mod input {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum InputAction {
        MoveLeft,
        MoveRight,
        Jump,
        Attack,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct InputState {
        pub pressed: Vec<InputAction>,
    }

    pub fn input_state() -> InputState {
        InputState {
            pressed: Vec::new(),
        }
    }

    pub fn press(state: InputState, action: InputAction) -> InputState {
        let mut pressed = state.pressed;
        if !pressed.contains(&action) {
            pressed.push(action);
        }
        InputState { pressed }
    }

    pub fn release(state: InputState, action: InputAction) -> InputState {
        InputState {
            pressed: state.pressed.into_iter().filter(|a| *a != action).collect(),
        }
    }

    pub fn is_pressed(state: &InputState, action: InputAction) -> bool {
        state.pressed.contains(&action)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn input_press_and_release_are_functional() {
            let state = input_state();
            let state = press(state, InputAction::Jump);
            assert!(is_pressed(&state, InputAction::Jump));
            let state = release(state, InputAction::Jump);
            assert!(!is_pressed(&state, InputAction::Jump));
        }
    }
}

pub mod ui {
    #[derive(Clone, Debug, PartialEq)]
    pub struct UiLabel {
        pub text: String,
        pub visible: bool,
    }

    pub fn ui_label(text: String, visible: bool) -> UiLabel {
        UiLabel { text, visible }
    }

    pub fn set_text(label: UiLabel, text: String) -> UiLabel {
        UiLabel { text, ..label }
    }

    pub fn set_visible(label: UiLabel, visible: bool) -> UiLabel {
        UiLabel { visible, ..label }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn ui_label_updates_are_immutable() {
            let label = ui_label("Hello".to_string(), true);
            let updated = set_text(label.clone(), "World".to_string());
            assert_eq!(label.text, "Hello");
            assert_eq!(updated.text, "World");
        }
    }
}

pub mod networking {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct NetworkPacket {
        pub from: i64,
        pub to: i64,
        pub payload: String,
    }

    pub fn network_packet(from: i64, to: i64, payload: String) -> NetworkPacket {
        NetworkPacket { from, to, payload }
    }

    pub fn is_for(packet: &NetworkPacket, recipient: i64) -> bool {
        packet.to == recipient
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn packet_recipient_check() {
            let packet = network_packet(1, 2, "ping".to_string());
            assert!(is_for(&packet, 2));
            assert!(!is_for(&packet, 3));
        }
    }
}

pub mod filesystem {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct FileRecord {
        pub path: String,
        pub contents: String,
    }

    pub fn file_record(path: String, contents: String) -> FileRecord {
        FileRecord { path, contents }
    }

    pub fn file_size(record: &FileRecord) -> usize {
        record.contents.len()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn file_size_matches_contents() {
            let record = file_record("a.txt".to_string(), "abc".to_string());
            assert_eq!(file_size(&record), 3);
        }
    }
}

pub mod threading {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Task {
        pub id: i64,
        pub priority: i64,
    }

    pub fn task(id: i64, priority: i64) -> Task {
        Task {
            id,
            priority: priority.max(0),
        }
    }

    pub fn higher_priority(left: &Task, right: &Task) -> bool {
        left.priority > right.priority
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn task_priority_is_non_negative() {
            let first = task(1, -5);
            assert_eq!(first.priority, 0);
            let other = task(2, 1);
            assert!(!higher_priority(&first, &other));
        }
    }
}

pub mod editor {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct EditorPlugin {
        pub name: String,
        pub enabled: bool,
    }

    pub fn editor_plugin(name: String, enabled: bool) -> EditorPlugin {
        EditorPlugin { name, enabled }
    }

    pub fn set_enabled(plugin: EditorPlugin, enabled: bool) -> EditorPlugin {
        EditorPlugin { enabled, ..plugin }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn editor_plugin_toggle() {
            let plugin = editor_plugin("GodotTools".to_string(), false);
            let plugin = set_enabled(plugin, true);
            assert!(plugin.enabled);
        }
    }
}

pub mod serialization {
    pub fn serialize_i64(value: i64) -> String {
        value.to_string()
    }

    pub fn deserialize_i64(value: &str) -> Option<i64> {
        value.trim().parse::<i64>().ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn i64_round_trip() {
            for value in [-7, 0, 42] {
                let serialized = serialize_i64(value);
                assert_eq!(deserialize_i64(&serialized), Some(value));
            }
            assert_eq!(deserialize_i64("not-a-number"), None);
        }
    }
}

pub mod math {
    pub fn clamp_f64(value: f64, min: f64, max: f64) -> f64 {
        if value < min {
            min
        } else if value > max {
            max
        } else {
            value
        }
    }

    pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
        a + (b - a) * t
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn math_helpers_match_expected() {
            assert_eq!(clamp_f64(1.5, 0.0, 1.0), 1.0);
            assert_eq!(lerp(0.0, 10.0, 0.25), 2.5);
        }
    }
}

pub mod testing {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct TestCase {
        pub name: String,
        pub passed: bool,
    }

    pub fn test_case(name: String, passed: bool) -> TestCase {
        TestCase { name, passed }
    }

    pub fn all_passed(cases: &[TestCase]) -> bool {
        cases.iter().all(|case| case.passed)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn test_suite_status() {
            let cases = vec![
                test_case("parity".to_string(), true),
                test_case("bounds".to_string(), true),
            ];
            assert!(all_passed(&cases));
        }
    }
}

pub mod build_support {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct BuildTarget {
        pub name: String,
        pub supported: bool,
    }

    pub fn build_target(name: String, supported: bool) -> BuildTarget {
        BuildTarget { name, supported }
    }

    pub fn supported_targets(targets: &[BuildTarget]) -> Vec<String> {
        targets
            .iter()
            .filter(|target| target.supported)
            .map(|target| target.name.clone())
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn build_target_filtering() {
            let targets = vec![
                build_target("linux".to_string(), true),
                build_target("wasm".to_string(), false),
            ];
            assert_eq!(supported_targets(&targets), vec!["linux".to_string()]);
        }
    }
}