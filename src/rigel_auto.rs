//! The hybrid brain: which Rigel features a model, a machine and a task need, with the owner's overrides on top.
//!
//! Pure functions, no I/O. The engine asks `advise` when it spawns a Rigel server and fills only the serving options the
//! owner left unset; Misty and the hub ask `for_task` to learn whether a job wants the System One route, the loop guard
//! or tiny-model sampling. Every choice comes back with a plain sentence saying why, so the owner can see and override it.
//!
//! Each feature has a mode: `auto` (the advisor decides), `on` (forced, with the advisor's number or the override) and
//! `off` (never touched). A number the owner sets always wins over the advisor's.

use crate::fit_ledger::{self, Routing, Sizes};
use crate::loop_guard;
use crate::serving::ServeFlags;
use serde::{Deserialize, Serialize};

const MIB: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    On,
    Off,
}

/// The owner's settings for the hybrid layer (`rigel_auto` in the hub settings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Master switch. Off means the advisor never changes anything.
    pub enabled: bool,
    /// Page a mixture-of-experts model's experts through VRAM slots when it is too big for the card.
    pub expert_paging: Mode,
    /// Keep evicted experts in host memory (`moe_cache_mib`).
    pub host_cache: Mode,
    /// Read dense layers ahead of the compute for a model bigger than free RAM (`layer_readahead`).
    pub readahead: Mode,
    /// Lock the first dense layers in RAM (`layer_resident_mib`).
    pub resident_layers: Mode,
    /// Route yes/no and choice questions through System One instead of free text.
    pub system_one: Mode,
    /// Watch agent tool loops for repeated calls.
    pub loop_guard: Mode,
    /// Temperature 1.0 and top-p 0.9 for models under `tiny_params`.
    pub tiny_sampling: Mode,
    /// Models under this many parameters count as tiny.
    pub tiny_params: u64,
    /// RAM kept free for the system and other programs, in MiB.
    pub ram_margin_mib: u64,
    /// Fixed numbers that win over the advisor's.
    pub moe_slots: Option<u32>,
    pub moe_cache_mib: Option<u32>,
    pub layer_readahead: Option<u32>,
    pub layer_resident_mib: Option<i32>,
    /// Loop guard window and thresholds.
    pub loop_window: usize,
    pub loop_steer_after: usize,
    pub loop_stop_after: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            enabled: true,
            expert_paging: Mode::Auto,
            host_cache: Mode::Auto,
            readahead: Mode::Auto,
            resident_layers: Mode::Auto,
            system_one: Mode::Auto,
            loop_guard: Mode::Auto,
            tiny_sampling: Mode::Auto,
            tiny_params: 100_000_000,
            ram_margin_mib: 2048,
            moe_slots: None,
            moe_cache_mib: None,
            layer_readahead: None,
            layer_resident_mib: None,
            loop_window: 12,
            loop_steer_after: 3,
            loop_stop_after: 6,
        }
    }
}

impl Settings {
    /// Errors for values that cannot work.
    pub fn check(&self) -> Result<(), String> {
        if self.loop_steer_after < 2 || self.loop_stop_after <= self.loop_steer_after {
            return Err("loop_stop_after must be above loop_steer_after, which must be at least 2".into());
        }
        if self.loop_window < self.loop_stop_after {
            return Err("loop_window must be at least loop_stop_after".into());
        }
        if self.moe_slots == Some(0) {
            return Err("moe_slots of 0 is no cache; turn expert_paging off instead".into());
        }
        if self.layer_resident_mib.is_some_and(|v| v < -1) {
            return Err("layer_resident_mib is -1, 0 or a size".into());
        }
        Ok(())
    }

    pub fn from_json(v: &serde_json::Value) -> Result<Settings, String> {
        let s: Settings = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        s.check()?;
        Ok(s)
    }
}

/// What the advisor knows about the machine right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Machine {
    pub free_ram_bytes: u64,
    /// Free VRAM the model may use; 0 with no usable GPU.
    pub free_vram_bytes: u64,
    /// Measured sequential read speed of the disk holding the model; 0 = unknown.
    pub disk_bytes_per_s: u64,
}

/// What the advisor knows about the model.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub file_bytes: u64,
    pub params: u64,
    pub layers: u32,
    /// Experts per layer (0 = dense) and experts used per token.
    pub experts: u32,
    pub top_k: u32,
    /// Share of the file that is routed experts, 0 to 1.
    pub expert_share: f64,
    pub kv_bytes: u64,
    pub work_bytes: u64,
    /// The rigel-server in use knows this architecture.
    pub rigel_knows: bool,
}

/// How the model will be served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Fits where it will run; nothing special.
    Fits,
    /// Fits, and small enough for the tiny preset.
    Tiny,
    /// A mixture-of-experts model too big for the card: experts paged through slots.
    PagedExperts,
    /// A dense model bigger than free RAM: layers streamed from the mapped file.
    StreamedDense,
    /// Does not fit even with Rigel's help.
    TooBig,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Advice {
    pub shape: Shape,
    /// The serving options the advisor wants set. Fields the owner set in a profile are applied over these.
    pub flags: ServeFlags,
    /// The advisor wants `engine = "rigel"` (the engine may already be chosen).
    pub wants_rigel: bool,
    /// One sentence per decision, including the ones it declined to make.
    pub notes: Vec<String>,
}

fn on(m: Mode, advisor_says: bool) -> bool {
    match m {
        Mode::On => true,
        Mode::Off => false,
        Mode::Auto => advisor_says,
    }
}

/// Decide the serving options for one model on one machine. `routing` is the measured hit curve from a trace replay, if
/// there is one; without it experts are assumed equally likely.
pub fn advise(s: &Settings, machine: &Machine, model: &Model, routing: Option<&Routing>) -> Advice {
    let mut a = Advice {
        shape: Shape::Fits,
        flags: ServeFlags::default(),
        wants_rigel: false,
        notes: vec![],
    };
    if !s.enabled {
        a.notes.push("rigel_auto is off: nothing was changed".into());
        return a;
    }
    let margin = s.ram_margin_mib * MIB;
    let ram_room = machine.free_ram_bytes.saturating_sub(margin);
    let (place, room) = if machine.free_vram_bytes > 0 {
        ("VRAM", machine.free_vram_bytes)
    } else {
        ("RAM", ram_room)
    };
    let need = model.file_bytes + model.kv_bytes + model.work_bytes;
    let moe = model.experts > 0 && model.expert_share > 0.0;

    if need <= room {
        if model.params > 0 && model.params < s.tiny_params {
            a.shape = Shape::Tiny;
            a.notes.push(format!(
                "a model of {} million parameters fits {place} with room to spare: no paging, no read-ahead",
                model.params / 1_000_000
            ));
        } else {
            a.notes.push(format!("the model fits {place}: served as it is"));
        }
    } else if moe && on(s.expert_paging, true) && (model.rigel_knows || s.expert_paging == Mode::On) {
        a.shape = Shape::PagedExperts;
        a.wants_rigel = true;
        a.flags.moe_direct_io = Some(true);
        let slots = match s.moe_slots {
            Some(n) => {
                a.notes.push(format!("moe_slots is {n}: set by the owner"));
                Some(n as u64)
            }
            None => plan_slots(model, machine, routing, &mut a.notes),
        };
        match slots {
            Some(n) => a.flags.moe_slots = Some(n.min(u32::MAX as u64) as u32),
            None => a.shape = Shape::TooBig,
        }
        let expert_bytes = (model.file_bytes as f64 * model.expert_share) as u64;
        let cache = match s.moe_cache_mib {
            Some(n) => Some(n as u64),
            None if on(s.host_cache, true) => {
                // what is left of RAM after the non-expert weights are held
                let held = model.file_bytes - expert_bytes.min(model.file_bytes);
                Some(ram_room.saturating_sub(held).min(expert_bytes) / MIB)
            }
            None => None,
        };
        if let Some(c) = cache.filter(|c| *c > 0) {
            a.flags.moe_cache_mib = Some(c.min(u32::MAX as u64) as u32);
            a.notes
                .push(format!("{c} MiB of host memory keeps evicted experts (moe_cache_mib)"));
        }
    } else if !moe && machine.free_vram_bytes == 0 || (!moe && need > machine.free_vram_bytes + ram_room) {
        // a dense model that RAM cannot hold
        let fits_disk = model.file_bytes > 0;
        if fits_disk && (s.readahead != Mode::Off || s.resident_layers != Mode::Off) && model.rigel_knows {
            a.shape = Shape::StreamedDense;
            a.wants_rigel = true;
            let slow = machine.disk_bytes_per_s > 0 && machine.disk_bytes_per_s < 500 * MIB;
            if let Some(n) = s.layer_readahead {
                a.flags.layer_readahead = Some(n);
            } else if on(s.readahead, true) {
                a.flags.layer_readahead = Some(if slow { 4 } else { 2 });
                a.notes
                    .push("dense layers are read ahead from the mapped file (layer_readahead)".into());
            }
            if let Some(n) = s.layer_resident_mib {
                a.flags.layer_resident_mib = Some(n);
            } else if on(s.resident_layers, true) {
                a.flags.layer_resident_mib = Some(-1);
                a.notes.push(
                    "the first layers are locked in RAM so the others do not evict them (layer_resident_mib)".into(),
                );
            }
            if machine.disk_bytes_per_s > 0 {
                let secs = model.file_bytes as f64 / machine.disk_bytes_per_s as f64;
                a.notes.push(format!(
                    "every token may read the whole file: about {secs:.1} s per token at this disk speed"
                ));
            }
        } else {
            a.shape = Shape::TooBig;
            a.notes
                .push("the model is bigger than free memory and streaming is off or unavailable".into());
        }
    } else {
        a.shape = Shape::TooBig;
        a.notes
            .push(format!("the model does not fit {place} and no paging mode applies"));
    }
    a
}

fn plan_slots(model: &Model, machine: &Machine, routing: Option<&Routing>, notes: &mut Vec<String>) -> Option<u64> {
    let layers = model.layers.max(1);
    let expert_total = (model.file_bytes as f64 * model.expert_share) as u64;
    let pool = layers as u64 * model.experts as u64;
    if pool == 0 {
        return None;
    }
    let expert_bytes = (expert_total / pool).max(1);
    let trunk = model.file_bytes.saturating_sub(expert_total);
    let sizes = Sizes {
        layers,
        moe_layers: layers,
        trunk_layer_bytes: trunk / layers as u64,
        fixed_bytes: 0,
        experts_per_layer: model.experts,
        top_k: model.top_k.max(1),
        expert_bytes,
        kv_bytes: model.kv_bytes,
        work_bytes: model.work_bytes,
    };
    let uniform = Routing::Uniform;
    let r = routing.unwrap_or(&uniform);
    let budget = if machine.free_vram_bytes > 0 {
        machine.free_vram_bytes
    } else {
        machine.free_ram_bytes
    };
    match fit_ledger::plan(&sizes, r, budget, machine.disk_bytes_per_s) {
        Ok(l) => {
            notes.push(format!(
                "{} expert slots in VRAM catch about {:.0} percent of the router's picks ({})",
                l.expert_slots,
                l.expert_hit_rate * 100.0,
                if routing.is_some() {
                    "measured routing"
                } else {
                    "assuming equal routing"
                }
            ));
            Some(l.expert_slots.max(model.top_k as u64))
        }
        Err(e) => {
            notes.push(format!("cannot page this model: {e}"));
            None
        }
    }
}

/// What kind of job a request is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    Chat,
    /// A tool-using agent loop (Misty).
    Agent,
    /// A fixed set of answers: yes/no, a choice, a score.
    Classify,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskPlan {
    /// Ask through the System One route (`/v1/systemone`), one letter at a time.
    pub system_one: bool,
    /// Watch tool calls with this guard config.
    pub loop_guard: Option<loop_guard::LoopGuardConfig>,
    /// Temperature and top-p for a tiny model.
    pub sampling: Option<(f32, f32)>,
    pub notes: Vec<String>,
}

/// What a job wants from the hybrid layer. `params` is the model's parameter count (0 = unknown).
pub fn for_task(s: &Settings, task: Task, params: u64) -> TaskPlan {
    let mut p = TaskPlan {
        system_one: false,
        loop_guard: None,
        sampling: None,
        notes: vec![],
    };
    if !s.enabled {
        return p;
    }
    if on(s.system_one, task == Task::Classify) {
        p.system_one = true;
        p.notes
            .push("a fixed-answer question goes through System One: one token, a confidence with it".into());
    }
    if on(s.loop_guard, task == Task::Agent) {
        p.loop_guard = Some(loop_guard::LoopGuardConfig {
            window: s.loop_window,
            steer_after: s.loop_steer_after,
            stop_after: s.loop_stop_after,
        });
        p.notes.push("the tool loop is watched for repeated calls".into());
    }
    let tiny = params > 0 && params < s.tiny_params;
    if on(s.tiny_sampling, tiny) {
        p.sampling = Some((1.0, 0.9));
        p.notes
            .push("a tiny model samples at temperature 1.0 and top-p 0.9".into());
    }
    p
}

/// The advice laid under the owner's own profile: a field the profile sets wins.
pub fn merged(profile: &ServeFlags, advice: &Advice) -> ServeFlags {
    profile.over(&advice.flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn moe() -> Model {
        Model {
            file_bytes: 40 * GIB,
            params: 70_000_000_000,
            layers: 40,
            experts: 64,
            top_k: 4,
            expert_share: 0.9,
            kv_bytes: GIB,
            work_bytes: GIB / 2,
            rigel_knows: true,
        }
    }

    fn dense() -> Model {
        Model {
            experts: 0,
            top_k: 0,
            expert_share: 0.0,
            file_bytes: 30 * GIB,
            params: 32_000_000_000,
            ..moe()
        }
    }

    fn tiny() -> Model {
        Model {
            experts: 0,
            top_k: 0,
            expert_share: 0.0,
            file_bytes: 60_000_000,
            params: 15_000_000,
            layers: 6,
            kv_bytes: 4 << 20,
            work_bytes: 1 << 20,
            ..moe()
        }
    }

    fn box_16gb_card() -> Machine {
        Machine {
            free_ram_bytes: 48 * GIB,
            free_vram_bytes: 16 * GIB,
            disk_bytes_per_s: 3 * GIB,
        }
    }

    #[test]
    fn a_model_that_fits_is_left_alone() {
        let m = Machine {
            free_vram_bytes: 80 * GIB,
            ..box_16gb_card()
        };
        let a = advise(&Settings::default(), &m, &moe(), None);
        assert_eq!(a.shape, Shape::Fits);
        assert!(!a.wants_rigel);
        assert_eq!(a.flags, ServeFlags::default());
    }

    #[test]
    fn a_tiny_model_is_tiny_and_never_paged() {
        let a = advise(&Settings::default(), &box_16gb_card(), &tiny(), None);
        assert_eq!(a.shape, Shape::Tiny);
        assert_eq!(a.flags, ServeFlags::default());
    }

    #[test]
    fn an_oversized_moe_gets_rigel_slots_and_a_host_cache() {
        let a = advise(&Settings::default(), &box_16gb_card(), &moe(), None);
        assert_eq!(a.shape, Shape::PagedExperts);
        assert!(a.wants_rigel);
        assert_eq!(a.flags.moe_direct_io, Some(true));
        assert!(a.flags.moe_slots.unwrap() >= 4);
        let cache = a.flags.moe_cache_mib.unwrap() as u64;
        assert!(cache > 0 && cache * MIB <= 48 * GIB);
        assert!(a.notes.iter().any(|n| n.contains("expert slots")));
    }

    #[test]
    fn measured_routing_changes_the_hit_rate_note_not_the_budget() {
        let skew = Routing::Measured(vec![(64, 0.8), (2560, 1.0)]);
        let a = advise(&Settings::default(), &box_16gb_card(), &moe(), Some(&skew));
        assert!(a.notes.iter().any(|n| n.contains("measured routing")));
        assert_eq!(a.shape, Shape::PagedExperts);
    }

    #[test]
    fn the_owners_numbers_win_over_the_advisor() {
        let s = Settings {
            moe_slots: Some(123),
            moe_cache_mib: Some(777),
            ..Settings::default()
        };
        let a = advise(&s, &box_16gb_card(), &moe(), None);
        assert_eq!((a.flags.moe_slots, a.flags.moe_cache_mib), (Some(123), Some(777)));
    }

    #[test]
    fn off_means_untouched_and_on_means_forced() {
        let off = Settings {
            host_cache: Mode::Off,
            ..Settings::default()
        };
        let a = advise(&off, &box_16gb_card(), &moe(), None);
        assert_eq!(a.flags.moe_cache_mib, None);
        // forced paging for an architecture the engine does not know
        let unknown = Model {
            rigel_knows: false,
            ..moe()
        };
        let auto = advise(&Settings::default(), &box_16gb_card(), &unknown, None);
        assert_eq!(auto.shape, Shape::TooBig);
        let forced = Settings {
            expert_paging: Mode::On,
            ..Settings::default()
        };
        assert_eq!(
            advise(&forced, &box_16gb_card(), &unknown, None).shape,
            Shape::PagedExperts
        );
    }

    #[test]
    fn a_dense_model_bigger_than_ram_is_streamed() {
        let m = Machine {
            free_ram_bytes: 16 * GIB,
            free_vram_bytes: 0,
            disk_bytes_per_s: 3 * GIB,
        };
        let a = advise(&Settings::default(), &m, &dense(), None);
        assert_eq!(a.shape, Shape::StreamedDense);
        assert_eq!(a.flags.layer_readahead, Some(2));
        assert_eq!(a.flags.layer_resident_mib, Some(-1));
        // a slow disk reads further ahead
        let slow = Machine {
            disk_bytes_per_s: 100 * MIB,
            ..m
        };
        assert_eq!(
            advise(&Settings::default(), &slow, &dense(), None)
                .flags
                .layer_readahead,
            Some(4)
        );
    }

    #[test]
    fn streaming_off_leaves_a_too_big_model_too_big() {
        let m = Machine {
            free_ram_bytes: 16 * GIB,
            free_vram_bytes: 0,
            disk_bytes_per_s: 0,
        };
        let s = Settings {
            readahead: Mode::Off,
            resident_layers: Mode::Off,
            ..Settings::default()
        };
        assert_eq!(advise(&s, &m, &dense(), None).shape, Shape::TooBig);
    }

    #[test]
    fn the_master_switch_changes_nothing() {
        let s = Settings {
            enabled: false,
            ..Settings::default()
        };
        let a = advise(&s, &box_16gb_card(), &moe(), None);
        assert_eq!((a.flags, a.wants_rigel), (ServeFlags::default(), false));
        assert_eq!(for_task(&s, Task::Agent, 0).loop_guard, None);
    }

    #[test]
    fn the_profile_wins_over_the_advice() {
        let a = advise(&Settings::default(), &box_16gb_card(), &moe(), None);
        let profile = ServeFlags {
            moe_slots: Some(9),
            ..ServeFlags::default()
        };
        let m = merged(&profile, &a);
        assert_eq!(m.moe_slots, Some(9));
        assert_eq!(m.moe_direct_io, Some(true));
    }

    #[test]
    fn each_task_gets_what_it_needs() {
        let s = Settings::default();
        let chat = for_task(&s, Task::Chat, 7_000_000_000);
        assert!(!chat.system_one && chat.loop_guard.is_none() && chat.sampling.is_none());
        let agent = for_task(&s, Task::Agent, 7_000_000_000);
        assert!(agent.loop_guard.is_some() && !agent.system_one);
        let classify = for_task(&s, Task::Classify, 7_000_000_000);
        assert!(classify.system_one && classify.loop_guard.is_none());
        let small = for_task(&s, Task::Chat, 15_000_000);
        assert_eq!(small.sampling, Some((1.0, 0.9)));
    }

    #[test]
    fn settings_parse_check_and_reject_typos() {
        let ok = Settings::from_json(&serde_json::json!({"expert_paging": "off", "moe_slots": 64})).unwrap();
        assert_eq!((ok.expert_paging, ok.moe_slots), (Mode::Off, Some(64)));
        assert!(Settings::from_json(&serde_json::json!({"expert_pagng": "off"})).is_err());
        assert!(Settings::from_json(&serde_json::json!({"loop_steer_after": 5, "loop_stop_after": 4})).is_err());
        assert!(Settings::from_json(&serde_json::json!({"moe_slots": 0})).is_err());
        assert!(Settings::from_json(&serde_json::json!({"layer_resident_mib": -5})).is_err());
        let round: Settings = serde_json::from_value(serde_json::to_value(Settings::default()).unwrap()).unwrap();
        assert_eq!(round, Settings::default());
    }
}
