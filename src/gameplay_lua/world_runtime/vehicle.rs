//! Vehicle Lua (`Vehicle` master script component).
//!
//! Vanilla installs `vehicle` (makeVehicleCallbacks), `config` (configValue
//! over base + dynamic config), `entity`, `mcontroller`
//! (makeMovementControllerCallbacks: the plain MovementController) and
//! `animator` (makeNetworkedAnimatorCallbacks) next to the shared `world` /
//! `message` / `root` / `sb`. The vehicle state is lent to the execution
//! frame for the call (`ExecutionFrame::vehicle`) and committed back.

use super::*;
use crate::entity::vehicle::VehicleState;

fn vehicle_frame(host: &mut HostState, id: u64) -> Result<&mut VehicleState> {
    host.frame_mut(id)?
        .vehicle
        .as_deref_mut()
        .context("vehicle callback outside a Vehicle execution frame")
}

/// Keep `entity.position` / `entity.velocity` in step with the controller.
fn sync_transform(host: &mut HostState, id: u64) -> Result<()> {
    let frame = host.frame_mut(id)?;
    if let Some(vehicle) = frame.vehicle.as_ref() {
        let (p, v) = (vehicle.mc.position, vehicle.mc.velocity);
        frame.transform.position = Vec2::new(p[0], p[1]);
        frame.transform.velocity = Vec2::new(v[0], v[1]);
    }
    Ok(())
}

/// `Vehicle::makeVehicleCallbacks`.
pub(super) fn dispatch_vehicle(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    match name {
        // entitiesLoungingIn(positionIndex).first(), or nil.
        "entityLoungingIn" => {
            let lounge = string_arg(args, 0)?.into_owned();
            let frame = host.frame_mut(id)?;
            let entity_id = frame.entity_id;
            let index = frame.vehicle.as_ref().context("vehicle callback outside a Vehicle execution frame")?
                .lounge_index(&lounge).with_context(|| format!("no lounge position '{lounge}'"))?;
            Ok(frame.world.environment.entities_lounging_in(entity_id, index).next().map_or(JsonValue::Null, |e| json!(e)))
        }
        "setPersistent" => {
            let persistent = crate::entity::vehicle::lua_bool(args.first());
            host.frame_mut(id)?.persistent = persistent;
            Ok(JsonValue::Null)
        }
        _ => vehicle_frame(host, id)?.callback(name, args),
    }
}

/// `config.getParameter` for a Vehicle: jsonMergeQueryDef over the base
/// and dynamic config.
pub(super) fn dispatch_vehicle_config(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    match name {
        "getParameter" => {
            let key = string_arg(args, 0)?.into_owned();
            let default = args.get(1).cloned().unwrap_or(JsonValue::Null);
            Ok(vehicle_frame(host, id)?.config_value(&key).unwrap_or(default))
        }
        _ => bail!("unsupported config callback {name}"),
    }
}

/// `makeMovementControllerCallbacks` over the Vehicle's MovementController.
pub(super) fn dispatch_vehicle_mcontroller(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let defaults = projectile::movement_defaults(host, name)?;
    let mc = &mut vehicle_frame(host, id)?.mc;
    let value = projectile::movement_controller_callback(mc, defaults, name, args)?;
    sync_transform(host, id)?;
    Ok(value)
}

/// `makeNetworkedAnimatorCallbacks` over the Vehicle's animator.
pub(super) fn dispatch_vehicle_animator(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    vehicle_frame(host, id)?.animator.callback(name, args)
}
