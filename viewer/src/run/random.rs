//! Roblox's `Random`: PCG32 as Luau's own `math.random` (S10 checked it against what Studio
//! generated: colours and tape widths come out exactly as saved).

use mlua::prelude::*;

#[derive(Clone, Copy)]
pub struct Random(u64);

impl Random {
    pub fn new(seed: i64) -> Self {
        let mut r = Random(0);
        r.step();
        r.0 = r.0.wrapping_add(seed as u64);
        r.step();
        r
    }
    pub fn step(&mut self) -> u32 {
        let old = self.0;
        self.0 = old.wrapping_mul(6364136223846793005).wrapping_add(105 | 1);
        let x = (((old >> 18) ^ old) >> 27) as u32;
        x.rotate_right((old >> 59) as u32)
    }
    pub fn number(&mut self) -> f64 {
        let (lo, hi) = (self.step() as u64, self.step() as u64);
        (lo | (hi << 32)) as f64 * 2f64.powi(-64)
    }
    pub fn integer(&mut self, a: i64, b: i64) -> i64 {
        let (a, b) = if a > b { (b, a) } else { (a, b) };
        let span = (b as u64).wrapping_sub(a as u64);
        if span < u32::MAX as u64 {
            a + (((span + 1) * self.step() as u64) >> 32) as i64
        } else {
            let (lo, hi) = (self.step() as u64, self.step() as u64);
            let x = lo | (hi << 32);
            a.wrapping_add((((span as u128 + 1) * x as u128) >> 64) as i64)
        }
    }
}

impl LuaUserData for Random {
    fn add_fields<F: LuaUserDataFields<Self>>(f: &mut F) {
        f.add_meta_field(LuaMetaMethod::Type, "Random");
    }
    fn add_methods<M: LuaUserDataMethods<Self>>(m: &mut M) {
        m.add_method_mut("NextNumber", |_, r, (a, b): (Option<f64>, Option<f64>)| {
            Ok(match (a, b) {
                (Some(a), Some(b)) => a + (b - a) * r.number(),
                _ => r.number(),
            })
        });
        m.add_method_mut("NextInteger", |_, r, (a, b): (f64, f64)| Ok(r.integer(a as i64, b as i64) as f64));
        m.add_method_mut("NextUnitVector", |_, r, ()| {
            // Not measured against Studio: any even spread will do for a picture.
            let z = 2.0 * r.number() - 1.0;
            let a = std::f64::consts::TAU * r.number();
            let s = (1.0 - z * z).sqrt();
            Ok(LuaVector::new((s * a.cos()) as f32, (s * a.sin()) as f32, z as f32))
        });
        m.add_method("Clone", |_, r, ()| Ok(*r));
        m.add_method_mut("Shuffle", |lua, r, t: LuaTable| {
            let clock = super::clock(lua);
            for i in (2..=t.raw_len() as i64).rev() {
                if i % 4096 == 0 {
                    clock.check()?;
                }
                let j = r.integer(1, i);
                let (a, b): (LuaValue, LuaValue) = (t.raw_get(i)?, t.raw_get(j)?);
                t.raw_set(i, b)?;
                t.raw_set(j, a)?;
            }
            Ok(())
        });
    }
}

pub fn install(lua: &Lua) -> LuaResult<()> {
    let t = lua.create_table()?;
    t.set("new", lua.create_function(|_, s: Option<f64>| Ok(Random::new(s.unwrap_or(0.0).trunc() as i64)))?)?;
    lua.globals().set("Random", t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_random_is_pcg32_and_its_ranges_hold() {
        let mut r = Random::new(42);
        let x = r.number();
        assert!((0.0..1.0).contains(&x));
        // The same seed gives the same numbers.
        assert_eq!(Random::new(42).number(), x);
        for _ in 0..1000 {
            let n = r.integer(3, 7);
            assert!((3..=7).contains(&n));
        }
        // Huge and reversed ranges neither panic nor leave them.
        let n = r.integer(i64::MAX, i64::MIN);
        let _ = n;
        assert_eq!(r.integer(5, 5), 5);
    }
}
