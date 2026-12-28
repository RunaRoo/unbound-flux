//! Protocol-747 ActorMovementController full-store payload.
//!
//! This is a nested NetElementGroup, not an EntityCreate or NetElementTop:
//! there is no leading full-state flag and no delta indexes/terminator.
//! Field order comes from MovementController and
//! ActorMovementController. Callers must supply real resolved state;
//! a collision bounding box is not a substitute for the asset polygon.

use crate::{game::Vec2, network::protocol::data_stream::DataWriter};
use anyhow::{bail, Context, Result};

pub(super) const POSITION_QUANTUM: f32 = 0.0125;
pub(super) const VELOCITY_QUANTUM: f32 = 0.00625;

#[derive(Debug, Clone, Copy)]
pub struct ActorAttachment {
    pub entity_id: i32,
    /// Vanilla size_t NPos is None; ordinary indexes are stored as index + 1.
    pub index: Option<u64>,
}

#[derive(Debug)]
pub struct ActorMovementWireState<'a> {
    pub collision_polygon: &'a [Vec2<f32>],
    pub mass: f32,
    pub position: Vec2<f32>,
    pub velocity: Vec2<f32>,
    pub rotation: f32,
    pub colliding: bool,
    pub collision_stuck: bool,
    pub null_colliding: bool,
    pub sticking_direction: Option<f32>,
    pub on_ground: bool,
    pub zero_g: bool,
    pub moving_collision: Option<ActorAttachment>,
    pub relative_surface_position: Vec2<f32>,
    pub walking: bool,
    pub running: bool,
    pub moving_direction: i8,
    pub facing_direction: i8,
    pub crouching: bool,
    pub flying: bool,
    pub falling: bool,
    pub can_jump: bool,
    pub jumping: bool,
    pub ground_movement: bool,
    pub liquid_movement: bool,
    pub anchor: Option<ActorAttachment>,
}

impl ActorMovementWireState<'_> {
    pub fn encode_store(&self) -> Result<Vec<u8>> {
        if !self.mass.is_finite() || self.mass < 0.0 {
            bail!("actor wire mass must be finite and not negative");
        }
        if !matches!(self.moving_direction, -1 | 1) || !matches!(self.facing_direction, -1 | 1) {
            bail!("actor wire directions must be -1 or 1");
        }
        let mut writer = DataWriter::new();
        writer.write_vlq_u64(self.collision_polygon.len() as u64);
        for vertex in self.collision_polygon {
            if !vertex.x.is_finite() || !vertex.y.is_finite() {
                bail!("actor collision polygon contains non-finite coordinates");
            }
            writer.write_f32(vertex.x);
            writer.write_f32(vertex.y);
        }
        writer.write_f32(self.mass);
        write_fixed(&mut writer, self.position.x, POSITION_QUANTUM)?;
        write_fixed(&mut writer, self.position.y, POSITION_QUANTUM)?;
        write_fixed(&mut writer, self.velocity.x, VELOCITY_QUANTUM)?;
        write_fixed(&mut writer, self.velocity.y, VELOCITY_QUANTUM)?;
        write_fixed(&mut writer, self.rotation, 0.01)?;
        writer.write_bool(self.colliding);
        writer.write_bool(self.collision_stuck);
        writer.write_bool(self.null_colliding);
        writer.write_bool(self.sticking_direction.is_some());
        if let Some(direction) = self.sticking_direction {
            if !direction.is_finite() { bail!("non-finite actor sticking direction"); }
            writer.write_f32(direction);
        }
        writer.write_bool(self.on_ground);
        writer.write_bool(self.zero_g);
        write_attachment(&mut writer, self.moving_collision)?;
        write_fixed(&mut writer, self.relative_surface_position.x, POSITION_QUANTUM)?;
        write_fixed(&mut writer, self.relative_surface_position.y, POSITION_QUANTUM)?;
        writer.write_bool(self.walking);
        writer.write_bool(self.running);
        writer.write_u8(u8::from(self.moving_direction > 0));
        writer.write_u8(u8::from(self.facing_direction > 0));
        writer.write_bool(self.crouching);
        writer.write_bool(self.flying);
        writer.write_bool(self.falling);
        writer.write_bool(self.can_jump);
        writer.write_bool(self.jumping);
        writer.write_bool(self.ground_movement);
        writer.write_bool(self.liquid_movement);
        write_attachment(&mut writer, self.anchor)?;
        Ok(writer.into_inner())
    }
}

fn write_attachment(writer: &mut DataWriter, attachment: Option<ActorAttachment>) -> Result<()> {
    writer.write_bool(attachment.is_some());
    if let Some(attachment) = attachment {
        writer.write_i32(attachment.entity_id);
        writer.write_vlq_u64(match attachment.index {
            Some(index) => index.checked_add(1).context("actor attachment index overflows Vanilla size encoding")?,
            None => 0,
        });
    }
    Ok(())
}

pub(super) fn write_fixed(writer: &mut DataWriter, value: f32, quantum: f32) -> Result<()> {
    if !value.is_finite() || !quantum.is_finite() || quantum <= 0.0 {
        bail!("actor fixed-point value and positive quantum must be finite");
    }
    // Vanilla NetElementFloating<float>::writeValue divides in float before
    // rounding. Promoting operands to f64 changes half-quantum decisions.
    let scaled = (value / quantum).round() as f64;
    // The positive endpoint is exclusive: i64::MAX rounds to 2^63 in f64.
    if !scaled.is_finite() || scaled < -9223372036854775808.0 || scaled >= 9223372036854775808.0 {
        bail!("fixed-point actor movement value overflows signed VLQ");
    }
    writer.write_vlq_i64(scaled as i64);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::protocol::data_stream::DataReader;

    #[test]
    fn fixed_point_matches_vanilla_float_division() {
        for (value, expected) in [(0.03125, 3), (-0.03125, -3), (12.5, 1000)] {
            let mut writer = DataWriter::new();
            write_fixed(&mut writer, value, POSITION_QUANTUM).unwrap();
            let bytes = writer.into_inner();
            let mut reader = DataReader::new(&bytes);
            assert_eq!(reader.read_vlq_i64().unwrap(), expected);
            reader.finish().unwrap();
        }
    }

    #[test]
    fn fixed_point_rejects_invalid_and_exclusive_upper_bound() {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, 9223372036854775808.0_f32] {
            assert!(write_fixed(&mut DataWriter::new(), value, 1.0).is_err());
        }
        assert!(write_fixed(&mut DataWriter::new(), 1.0, 0.0).is_err());
        assert!(write_fixed(&mut DataWriter::new(), -9223372036854775808.0_f32, 1.0).is_ok());
    }

    #[test]
    fn initial_store_matches_reference_fixture() {
        let polygon = [Vec2::new(-0.5, 0.0), Vec2::new(0.5, 0.0), Vec2::new(0.0, 1.0)];
        let state = ActorMovementWireState {
            collision_polygon: &polygon, mass: 2.0,
            position: Vec2::new(12.5, -0.03125), velocity: Vec2::new(1.0, -2.0),
            rotation: 0.0, colliding: true, collision_stuck: false,
            null_colliding: true, sticking_direction: Some(0.5),
            on_ground: true, zero_g: false,
            moving_collision: Some(ActorAttachment { entity_id: 17, index: Some(0) }),
            relative_surface_position: Vec2::new(0.0, 0.0),
            walking: true, running: false, moving_direction: -1, facing_direction: 1,
            crouching: false, flying: true, falling: false, can_jump: true,
            jumping: false, ground_movement: true, liquid_movement: false,
            anchor: Some(ActorAttachment { entity_id: -7, index: None }),
        };
        let expected = include_bytes!("../../tests/fixtures/actor-movement-initial-747.bin");
        assert_eq!(state.encode_store().unwrap().as_slice(), expected.as_slice());
    }
}
