//! Springs and motion settings. A spring settles (snaps to its target and reports idle) so the frame
//! scheduler can stop rendering.

use crate::settings::{AnimSpeed, Settings, Tri};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringCfg {
    pub stiffness: f32,
    pub damping: f32,
}

impl SpringCfg {
    /// Slightly bouncy (damping ratio ~0.8): the island morph.
    pub const ISLAND: SpringCfg = SpringCfg { stiffness: 420.0, damping: 33.0 };
    /// No overshoot.
    pub const SMOOTH: SpringCfg = SpringCfg { stiffness: 300.0, damping: 34.64 };

    pub fn critical(stiffness: f32) -> SpringCfg {
        SpringCfg { stiffness, damping: 2.0 * stiffness.sqrt() }
    }

    /// Applies "animation speed" and "reduce motion" (reduce motion = no bounce).
    pub fn tuned(self, s: &Settings) -> SpringCfg {
        let k = match s.island.animation_speed {
            AnimSpeed::Relaxed => 0.6,
            AnimSpeed::Normal => 1.0,
            AnimSpeed::Quick => 2.0, // ~1/3 less time to settle
        };
        let stiffness = self.stiffness * k;
        if reduce_motion(s) {
            SpringCfg::critical(stiffness)
        } else {
            SpringCfg { stiffness, damping: self.damping * k.sqrt() }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    /// Settle threshold in value units (0.25 px for sizes, 0.002 for 0..1 blends).
    pub eps: f32,
}

impl Spring {
    pub fn new(value: f32, eps: f32) -> Self {
        Self { value, velocity: 0.0, target: value, eps }
    }

    pub fn set(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, v: f32) {
        self.value = v;
        self.target = v;
        self.velocity = 0.0;
    }

    pub fn settled(&self) -> bool {
        self.value == self.target && self.velocity == 0.0
    }

    /// Advances by `dt` seconds; returns true while still moving.
    pub fn step(&mut self, dt: f32, cfg: SpringCfg) -> bool {
        if self.settled() {
            return false;
        }
        // Semi-implicit Euler in <= 4 ms substeps: stable for any frame time.
        let n = (dt / 0.004).ceil().clamp(1.0, 64.0) as usize;
        let h = dt / n as f32;
        for _ in 0..n {
            let a = -cfg.stiffness * (self.value - self.target) - cfg.damping * self.velocity;
            self.velocity += a * h;
            self.value += self.velocity * h;
        }
        if (self.value - self.target).abs() < self.eps && self.velocity.abs() < self.eps * 10.0 {
            self.snap(self.target);
            return false;
        }
        true
    }
}

pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// accessibility.reduce_motion, resolving "same as Windows" via SPI_GETCLIENTAREAANIMATION.
pub fn reduce_motion(s: &Settings) -> bool {
    match s.accessibility.reduce_motion {
        Tri::On => true,
        Tri::Off => false,
        Tri::System => unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
            let mut on = windows::core::BOOL(1);
            let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
            !on.as_bool()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_settles() {
        let mut s = Spring::new(0.0, 0.25);
        s.set(100.0);
        let mut frames = 0;
        while s.step(1.0 / 60.0, SpringCfg::ISLAND) {
            frames += 1;
            assert!(frames < 120, "spring did not settle");
        }
        assert_eq!(s.value, 100.0);
        assert!(!s.step(1.0 / 60.0, SpringCfg::ISLAND));
    }
}
