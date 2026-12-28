//! Canonical Vanilla `sb` namespace PUC-Lua/mlua adapter.
//!
//! Scalar semantics are shared with every VM through
//! `host::call_utility_base`. Only stateful VM objects remain backend-specific.

use crate::{
    starbound_lua::{
        host::{call_utility_base, perlin_seed},
        json::{json_to_lua, lua_to_json},
    },
    worldgen::{
        perlin::Perlin,
        random::{process_u64, RandomSource},
    },
};
use mlua::{Lua, MultiValue, Value as LuaValue};

const SCALAR_UTILITY_CALLBACKS: &[&str] = &[
    "nrand",
    "makeUuid",
    "logInfo",
    "logWarn",
    "logError",
    "setLogMap",
    "printJson",
    "print",
    "interpolateSinEase",
    "replaceTags",
    "jsonMerge",
    "jsonQuery",
    "staticRandomI32",
    "staticRandomI32Range",
    "staticRandomDouble",
    "staticRandomDoubleRange",
];

pub fn install_utility_api(lua: &Lua) -> mlua::Result<()> {
    let sb = lua.create_table()?;

    for &callback in SCALAR_UTILITY_CALLBACKS {
        sb.set(
            callback,
            lua.create_function(move |lua, values: MultiValue| {
                let arguments = values
                    .into_iter()
                    .map(lua_to_json)
                    .collect::<mlua::Result<Vec<_>>>()?;
                let output = call_utility_base(callback, &arguments)
                    .map_err(mlua::Error::external)?;
                json_to_lua(lua, &output)
            })?,
        )?;
    }

    sb.set("makeRandomSource", lua.create_function(|lua, seed: Option<u64>| {
        lua.create_userdata(LuaRandomSource(RandomSource::new(
            seed.unwrap_or_else(process_u64),
        )))
    })?)?;

    sb.set("makePerlinSource", lua.create_function(|lua, config: LuaValue| {
        let config = lua_to_json(config)?;
        let seed = perlin_seed(&config).map_err(mlua::Error::external)?;
        let perlin = Perlin::from_json(&config, seed, "sb.makePerlinSource")
            .map_err(mlua::Error::external)?;
        lua.create_userdata(LuaPerlin(perlin))
    })?)?;

    lua.globals().set("sb", sb)
}

struct LuaRandomSource(RandomSource);

impl mlua::UserData for LuaRandomSource {
    fn add_methods<M: mlua::UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method_mut("init", |_, this, seed: Option<u64>| {
            this.0.reseed(seed.unwrap_or_else(process_u64));
            Ok(())
        });
        methods.add_method_mut("addEntropy", |_, this, seed: Option<u64>| {
            this.0.add_entropy(seed.unwrap_or_else(process_u64));
            Ok(())
        });
        methods.add_method_mut("randu32", |_, this, ()| Ok(this.0.u32()));
        methods.add_method_mut("randu64", |_, this, ()| Ok(this.0.u64() as i64));
        methods.add_method_mut("randi32", |_, this, ()| Ok(this.0.i32()));
        methods.add_method_mut("randi64", |_, this, ()| Ok(this.0.i64()));
        methods.add_method_mut("randb", |_, this, ()| Ok(this.0.bool()));
        methods.add_method_mut("randf", |_, this, values: MultiValue| {
            let values = values.into_iter().collect::<Vec<_>>();
            match values.as_slice() {
                [left, right] => {
                    let minimum = lua_f64(left.clone())? as f32;
                    let maximum = lua_f64(right.clone())? as f32;
                    if maximum < minimum {
                        return Err(mlua::Error::external(
                            "Maximum bound in randf must be >= minimum bound!",
                        ));
                    }
                    Ok(this.0.f32_range(minimum, maximum))
                }
                _ => Ok(this.0.f32()),
            }
        });
        methods.add_method_mut("randd", |_, this, values: MultiValue| {
            let values = values.into_iter().collect::<Vec<_>>();
            match values.as_slice() {
                [left, right] => {
                    let minimum = lua_f64(left.clone())?;
                    let maximum = lua_f64(right.clone())?;
                    if maximum < minimum {
                        return Err(mlua::Error::external(
                            "Maximum bound in randd must be >= minimum bound!",
                        ));
                    }
                    Ok(this.0.f64_range(minimum, maximum))
                }
                _ => Ok(this.0.f64()),
            }
        });
        methods.add_method_mut("randInt", |_, this, values: MultiValue| {
            let values = values.into_iter().collect::<Vec<_>>();
            match values.as_slice() {
                [maximum] => Ok(this.0.i64_range(0, lua_i64(maximum.clone())?)),
                [minimum, maximum] => {
                    let minimum = lua_i64(minimum.clone())?;
                    let maximum = lua_i64(maximum.clone())?;
                    if maximum < minimum {
                        return Err(mlua::Error::external(
                            "Maximum bound in randInt must be >= minimum bound!",
                        ));
                    }
                    Ok(this.0.i64_range(minimum, maximum))
                }
                _ => Err(mlua::Error::external(
                    "randInt requires one or two integer bounds",
                )),
            }
        });
        methods.add_method_mut("randUInt", |_, this, values: MultiValue| {
            let values = values.into_iter().collect::<Vec<_>>();
            match values.as_slice() {
                [maximum] => Ok(this.0.u64_range(0, lua_u64(maximum.clone())?) as i64),
                [minimum, maximum] => {
                    let minimum = lua_u64(minimum.clone())?;
                    let maximum = lua_u64(maximum.clone())?;
                    if maximum < minimum {
                        return Err(mlua::Error::external(
                            "Maximum bound in randUInt must be >= minimum bound!",
                        ));
                    }
                    Ok(this.0.u64_range(minimum, maximum) as i64)
                }
                _ => Err(mlua::Error::external(
                    "randUInt requires one or two unsigned integer bounds",
                )),
            }
        });
    }
}

struct LuaPerlin(Perlin);

impl mlua::UserData for LuaPerlin {
    fn add_methods<M: mlua::UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("get", |_, this, values: MultiValue| {
            let values = values.into_iter().collect::<Vec<_>>();
            match values.as_slice() {
                [x] => Ok(this.0.get1(lua_f64(x.clone())? as f32)),
                [x, y] => Ok(this.0.get2(
                    lua_f64(x.clone())? as f32,
                    lua_f64(y.clone())? as f32,
                )),
                [x, y, z] => Ok(this.0.get3(
                    lua_f64(x.clone())? as f32,
                    lua_f64(y.clone())? as f32,
                    lua_f64(z.clone())? as f32,
                )),
                _ => Err(mlua::Error::external(
                    "PerlinSource:get requires one, two, or three coordinates",
                )),
            }
        });
    }
}

fn lua_f64(value: LuaValue) -> mlua::Result<f64> {
    match value {
        LuaValue::Integer(value) => Ok(value as f64),
        LuaValue::Number(value) if value.is_finite() => Ok(value),
        other => Err(mlua::Error::external(format!(
            "expected numeric bound, got {other:?}"
        ))),
    }
}

fn lua_i64(value: LuaValue) -> mlua::Result<i64> {
    match value {
        LuaValue::Integer(value) => Ok(value),
        LuaValue::Number(value)
            if value.is_finite()
                && value.fract() == 0.0
                && value >= i64::MIN as f64
                && value <= i64::MAX as f64 => Ok(value as i64),
        other => Err(mlua::Error::external(format!(
            "expected integer, got {other:?}"
        ))),
    }
}

fn lua_u64(value: LuaValue) -> mlua::Result<u64> {
    match value {
        LuaValue::Integer(value) if value >= 0 => Ok(value as u64),
        LuaValue::Number(value)
            if value.is_finite()
                && value.fract() == 0.0
                && value >= 0.0
                && value <= u64::MAX as f64 => Ok(value as u64),
        other => Err(mlua::Error::external(format!(
            "expected unsigned integer, got {other:?}"
        ))),
    }
}
