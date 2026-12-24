//! チームシミュレーション(本家 `models/simulation/team-simulator.ts` と `pages/simulation.vue` の計算部分)

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::box_sim::{BoxResult, BoxSimulator};
use crate::config::{Config, TeamScoreWeights};
use crate::cooking::{self, ChanceWeekEffect, EvaluatedCooking};
use crate::data::{berry_energy_at, master, SkillKind, Specialty, SubSkillKind};
use crate::evaluate_table::EvaluateTable;
use crate::filter::filter_pokemon;
use crate::help_rate::HelpRate;
use crate::js;
use crate::sim_pokemon::{BoxPokemon, SimPokemon};
use crate::simulator::{HelpOption, Mode, PokemonSimulator, TeamCtx};

/// ナイトキャップピカチュウ(本家 `data/nightcap_pikachu.js`)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NightCapPikachu {
    pub lv: f64,
    pub time: f64,
    pub help_num: f64,
    pub b_ep_d: f64,
    /// (食材インデックス, 個数/回)
    pub food_list: Vec<(usize, f64)>,
    pub food_count: Vec<f64>,
}

impl NightCapPikachu {
    pub fn get(lv: f64) -> NightCapPikachu {
        let m = master();
        let list = &m.night_cap_pikachu;
        let i = (js::min(js::max(1.0, lv), list.len() as f64) - 1.0) as usize;
        let row = &list[i];
        let foods = ["とくせんリンゴ", "リラックスカカオ", "あまいミツ"];
        let food_list: Vec<(usize, f64)> = foods
            .iter()
            .zip(&row.food_num_list)
            .map(|(name, &num)| (m.food_index(name).expect("食材"), num))
            .collect();
        let help_num = 86400.0 / row.time;
        let ubu = m.berry("ウブ").map(|b| b.energy).unwrap_or(f64::NAN);
        let b_ep_d = help_num * berry_energy_at(ubu, lv) * (1.0 - 0.16 * row.food_num_list.len() as f64);
        let mut food_count = vec![0.0; m.foods.len()];
        for (k, name) in foods.iter().enumerate() {
            let idx = m.food_index(name).expect("食材");
            food_count[idx] = if row.food_num_list.len() > k { help_num * 0.16 * row.food_num_list[k] } else { 0.0 };
        }
        NightCapPikachu { lv, time: row.time, help_num, b_ep_d, food_list, food_count }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TeamMember {
    Pokemon { pokemon: Box<SimPokemon>, shard_bonus: f64 },
    NightCapPikachu(NightCapPikachu),
}

impl TeamMember {
    pub fn food_count(&self) -> &[f64] {
        match self {
            TeamMember::Pokemon { pokemon, .. } => &pokemon.food_count,
            TeamMember::NightCapPikachu(p) => &p.food_count,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CookingResult {
    /// マスターの料理インデックス
    pub cooking: usize,
    pub fix_energy: f64,
    pub energy: f64,
    pub success_power: f64,
    pub add_energy: f64,
    pub pot_size: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamResult {
    pub before_energy: Option<f64>,
    pub energy: f64,
    pub raw_energy: f64,
    pub berry_energy: f64,
    pub skill_energy: f64,
    pub energy_shard: f64,
    pub research_exp: f64,
    #[serde(default)]
    pub shard_bonus: f64,
    #[serde(default)]
    pub research_exp_bonus: f64,
    pub bonus_shard: f64,
    pub skill_shard: f64,
    pub skill_candy: f64,
    pub today_shard: f64,
    pub today_research_exp: f64,
    pub score: f64,
    #[serde(default)]
    pub energy_score: f64,
    #[serde(default)]
    pub candy_score: f64,
    #[serde(default)]
    pub total_shards: f64,
    #[serde(default)]
    pub shard_to_energy: f64,
    #[serde(default)]
    pub candy_weight: f64,
    #[serde(default)]
    pub shard_weight: f64,
    pub shard_bonus_count: f64,
    pub research_exp_bonus_count: f64,
    pub pokemon_list: Vec<TeamMember>,
    pub use_food_num: Vec<f64>,
    pub add_food_num: Vec<f64>,
    pub default_food_num: Vec<f64>,
    pub food_num: Vec<f64>,
    pub cooking_power_up_effect_list: Vec<f64>,
    pub remain_food_energy: f64,
    pub cooking_list: Vec<CookingResult>,
}

/// チームシミュレーションの入力(Worker 1つ分)
pub struct TeamInput<'a> {
    pub config: &'a Config,
    pub target_num: usize,
    pub pickup: usize,
    pub top_list: Vec<usize>,
    pub fixed_pokemon_list: &'a [SimPokemon],
    pub target_pokemon_list: &'a [SimPokemon],
    pub box_pokemon_list: &'a [BoxPokemon],
}

/// 組み合わせの列挙(本家 getCombinations)
fn for_each_combination(pickup: usize, target_num: usize, top_list: &[usize], scores: &[f64], mut f: impl FnMut(&[usize], f64)) {
    if pickup == 0 {
        f(&[], 0.0);
        return;
    }
    for &top in top_list {
        let mut combination: Vec<usize> = (0..pickup).map(|i| if i == 0 { top } else { i + top }).collect();
        let limit: Vec<i64> = (0..pickup).map(|i| if i > 0 { target_num as i64 - pickup as i64 + i as i64 } else { top as i64 }).collect();
        'outer: loop {
            let mut about = 0.0;
            for &i in &combination {
                about += scores.get(i).copied().unwrap_or(f64::NAN);
            }
            f(&combination, about);

            let mut i = pickup;
            loop {
                if i == 0 {
                    break 'outer;
                }
                i -= 1;
                combination[i] += 1;
                if combination[i] as i64 > limit[i] {
                    if i == 0 {
                        break 'outer;
                    }
                } else {
                    for j in i + 1..pickup {
                        combination[j] = combination[j - 1] + 1;
                    }
                    break;
                }
            }
        }
    }
}

/// 1スレッド分のチーム評価コンテキスト（ホットループ用の作業バッファを保持）
pub(crate) struct TeamEvalEnv<'a> {
    config: &'a Config,
    pub(crate) pool: Vec<SimPokemon>,
    box_pokemon_list: &'a [BoxPokemon],
    sort_by_energy: bool,
    food_len: usize,
    night_cap: Option<NightCapPikachu>,
    cooking_chance_cache: HashMap<u64, ChanceWeekEffect>,
    target_cooking_list: Vec<EvaluatedCooking>,
    cooking_timing_list: Vec<(f64, usize)>,
    is_sunday_list: Vec<bool>,
    initial_change: f64,
    initial_pot_up: f64,
    #[allow(dead_code)]
    pub(crate) has_initial_buff: bool,
    pub(crate) allow_refine_cooking: bool,
    food_energy_map: Vec<Option<f64>>,
    event_food_idx: Option<usize>,
    simulator: PokemonSimulator,
    help_rate: HelpRate,
    multi_day: bool,
    pub(crate) day_length: f64,
    default_food_num: Vec<f64>,
    required_type_num: Vec<(String, f64)>,
    metronome_len: f64,
    req_berry: f64,
    req_food: f64,
    req_skill: f64,
    pool_candy_limit: Vec<f64>,
    foods_by_energy: Vec<(usize, f64)>,
    add_food_num: Vec<f64>,
    food_num: Vec<f64>,
    use_food_num: Vec<f64>,
    cooking_results: Vec<CookingResult>,
    remain: Vec<(usize, f64, f64)>,
}

impl<'a> TeamEvalEnv<'a> {
    pub(crate) fn new(
        config: &'a Config,
        pool: Vec<SimPokemon>,
        box_pokemon_list: &'a [BoxPokemon],
    ) -> Self {
        let m = master();
        let sim = &config.simulation;
        let ts = &config.team_simulation;
        let sort_by_energy = ts.sort_by_energy;
        let food_len = m.foods.len();
        let free_candy = config.candy.free_candy();

        let night_cap = if ts.night_cap_pikachu > 0.0 {
            let mut p = NightCapPikachu::get(ts.night_cap_pikachu);
            let berry_list: Option<Vec<String>> = if sim.field == "ワカクサ本島" {
                Some(sim.berry_list.clone())
            } else {
                m.field(&sim.field).and_then(|f| f.berry_list.clone())
            };
            if berry_list.is_some_and(|l| l.iter().any(|x| x == "ウブ")) {
                p.b_ep_d *= 2.0;
            }
            Some(p)
        } else {
            None
        };

        let cooking_list = cooking::evaluate_lv_list(Some(sim));
        let sort_desc = |mut l: Vec<EvaluatedCooking>| {
            l.sort_by(|a, b| js::cmp_num(b.fix_add_energy, a.fix_add_energy));
            l
        };
        let target_cooking_list: Vec<EvaluatedCooking> = match sim.cooking_type() {
            Some(t) => sort_desc(
                cooking_list.iter().filter(|c| c.cooking().cooking_type == t && (c.enable || c.cooking().food_num == 0.0)).cloned().collect(),
            ),
            None => {
                if sim.cooking_type.as_deref().is_some_and(|x| !x.is_empty()) {
                    Vec::new()
                } else {
                    sort_desc(
                        cooking_list
                            .iter()
                            .filter(|c| sim.enable_cooking.get(&c.cooking().name).copied().unwrap_or(false) || c.cooking().food_num == 0.0)
                            .cloned()
                            .collect(),
                    )
                }
            }
        };

        let mut cooking_timing_list: Vec<(f64, usize)> = Vec::new();
        match ts.day {
            Some(day) if ts.until_sunday => {
                let total_slots = ((7.0 - day).max(1.0) * 3.0) as usize;
                let num = ts.cooking_num.max(0.0).ceil() as usize;
                let offset = total_slots.saturating_sub(num);
                for k in 0..num {
                    let slot = offset + k;
                    cooking_timing_list.push(((day + (slot / 3) as f64) % 7.0, slot % 3));
                }
            }
            Some(day) => {
                let mut i = 0.0;
                while i < ts.cooking_num {
                    cooking_timing_list.push(((day + (i / 3.0).floor()) % 7.0, (i % 3.0) as usize));
                    i += 1.0;
                }
            }
            None => {
                for i in 0..21 {
                    cooking_timing_list.push(((i / 3) as f64, i % 3));
                }
            }
        }
        let is_sunday_list: Vec<bool> = cooking_timing_list.iter().map(|&(w, _)| w == 6.0).collect();

        let mut food_common_rate = match ts.day {
            None => ((2.0 * 0.1 + 0.9) * 6.0 + (3.0 * 0.3 + 0.7)) / 7.0,
            Some(6.0) => 1.3,
            Some(_) => 1.1,
        };
        let initial_change = ts.initial_cooking_change.unwrap_or(0.0);
        let initial_pot_up = ts.initial_cooking_power_up.filter(|v| *v != 0.0 && !v.is_nan()).unwrap_or(0.0);
        let has_initial_buff = (initial_change != 0.0 && !initial_change.is_nan()) || initial_pot_up != 0.0;
        if initial_change != 0.0 && !initial_change.is_nan() {
            food_common_rate = 0.0;
            let length = if ts.day.is_some() { 3 } else { 21 };
            let capped_initial = js::min(initial_change.max(0.0), 0.7);
            let mut no_success = 1.0;
            for i in 0..length {
                let sunday = i >= 18 || ts.day == Some(6.0);
                let base = if sunday { 0.3 } else { 0.1 };
                let success = js::min(base + capped_initial * no_success, 1.0);
                no_success *= 1.0 - success;
                food_common_rate += 1.0 + success * if sunday { 2.0 } else { 1.0 };
            }
            food_common_rate /= length as f64;
        }
        food_common_rate *= sim.cooking_weight;
        let mut food_energy_map: Vec<Option<f64>> = vec![None; food_len];
        for c in &cooking_list {
            let cooking = c.cooking();
            for cf in &cooking.food_list {
                let v = m.foods[cf.food].energy * cooking.rate * c.recipe_lv_bonus * c.event_food_rate * food_common_rate;
                let cur = food_energy_map[cf.food].unwrap_or(0.0);
                food_energy_map[cf.food] = Some(js::max(if cur == 0.0 || cur.is_nan() { 0.0 } else { cur }, v));
            }
        }
        let event_food_idx = sim.event_bonus.food.as_deref().and_then(|n| m.food_index(n));

        let simulator = PokemonSimulator::new(config.clone(), Mode::Team);
        let help_rate = HelpRate::new(config, None);

        let multi_day = ts.day.is_none() || (ts.until_sunday && ts.day_length.is_some_and(|d| d > 1.0));
        let day_length = if ts.day.is_none() {
            7.0
        } else if ts.until_sunday {
            ts.day_length.unwrap_or(1.0).max(1.0)
        } else {
            1.0
        };
        let mut default_food_num = vec![0.0; food_len];
        for (name, &v) in &config.food_default_num {
            if let Some(i) = m.food_index(name) {
                default_food_num[i] = v;
            }
        }
        let required_type_num: Vec<(String, f64)> = ts.require.type_num.iter().filter(|(_, n)| **n > 0.0).map(|(t, n)| (t.clone(), *n)).collect();
        let metronome_len = m.metronome_target.len() as f64;
        let req = &ts.require;
        let req_berry = req.specialty_num.get("きのみ").copied().unwrap_or(0.0);
        let req_food = req.specialty_num.get("食材").copied().unwrap_or(0.0);
        let req_skill = req.specialty_num.get("スキル").copied().unwrap_or(0.0);
        let pool_candy_limit: Vec<f64> = pool
            .iter()
            .map(|p| config.candy.bag.get(&p.base().candy_name).copied().unwrap_or(0.0) + free_candy * 5.0)
            .collect();
        let mut foods_by_energy: Vec<(usize, f64)> = (0..food_len).map(|f| (f, m.foods[f].energy)).collect();
        foods_by_energy.sort_by(|a, b| js::cmp_num(b.1, a.1));

        Self {
            config,
            pool,
            box_pokemon_list,
            sort_by_energy,
            food_len,
            night_cap,
            cooking_chance_cache: HashMap::new(),
            target_cooking_list,
            cooking_timing_list,
            is_sunday_list,
            initial_change,
            initial_pot_up,
            has_initial_buff,
            allow_refine_cooking: true,
            food_energy_map,
            event_food_idx,
            simulator,
            help_rate,
            multi_day,
            day_length,
            default_food_num,
            required_type_num,
            metronome_len,
            req_berry,
            req_food,
            req_skill,
            pool_candy_limit,
            foods_by_energy,
            add_food_num: vec![0.0; food_len],
            food_num: vec![0.0; food_len],
            use_food_num: vec![0.0; food_len],
            cooking_results: Vec::with_capacity(21),
            remain: Vec::with_capacity(food_len),
        }
    }

    /// 1チームを評価し、`rank_value > border_score` なら `Some(TeamResult)` を返す
    pub(crate) fn evaluate_members(&mut self, members: &[usize], border_score: f64) -> Result<Option<TeamResult>, String> {
        let config = self.config;
        let sim = &config.simulation;
        let ts = &config.team_simulation;
        let req = &ts.require;
        let mlen = members.len();

        let mut help_bonus_count = 0.0;
        let mut genki_bonus_count = 0.0;
        let mut shard_bonus_count = 0.0;
        let mut suimin_count = 0.0;
        let mut research_count = 0.0;
        let mut legend_num = 0;
        let mut use_total_shard = 0.0;
        let mut use_candies: [(&str, f64); 5] = [("", 0.0); 5];
        let mut use_candies_len = 0usize;
        let mut no_dup: [Option<usize>; 5] = [None; 5];
        let mut no_dup_len = 0usize;
        let (mut sp_berry, mut sp_food, mut sp_skill) = (0.0, 0.0, 0.0);

        for &i in members.iter() {
            let p = &self.pool[i];
            let base = p.base();
            let bidx = p.box_index();
            if no_dup[..no_dup_len].contains(&bidx) {
                return Ok(None);
            }
            no_dup[no_dup_len] = bidx;
            no_dup_len += 1;

            help_bonus_count += p.has_sub_skill(SubSkillKind::HelpBonus) as i32 as f64;
            genki_bonus_count += p.has_sub_skill(SubSkillKind::GenkiBonus) as i32 as f64;
            shard_bonus_count += p.has_sub_skill(SubSkillKind::ShardBonus) as i32 as f64;
            suimin_count += p.has_sub_skill(SubSkillKind::SleepExpBonus) as i32 as f64;
            legend_num += base.legend as i32;
            use_total_shard += p.use_shard;
            if p.use_candy > 0.0 {
                let cname = base.candy_name.as_str();
                let used = if let Some(entry) = use_candies[..use_candies_len].iter_mut().find(|(n, _)| *n == cname) {
                    entry.1 += p.use_candy;
                    entry.1
                } else {
                    use_candies[use_candies_len] = (cname, p.use_candy);
                    use_candies_len += 1;
                    p.use_candy
                };
                if used > self.pool_candy_limit[i] {
                    return Ok(None);
                }
            }
            match base.specialty {
                Specialty::Berry => sp_berry += 1.0,
                Specialty::Food => sp_food += 1.0,
                Specialty::Skill => sp_skill += 1.0,
                Specialty::All => {}
            }
            if sim.research_rank_max && p.has_sub_skill(SubSkillKind::ResearchExpBonus) {
                research_count += 1.0;
            }
        }

        if suimin_count < req.suimin_exp || sp_berry < self.req_berry || sp_food < self.req_food || sp_skill < self.req_skill {
            return Ok(None);
        }
        if req.healer && !members.iter().any(|&i| is_team_healer(&self.pool[i])) {
            return Ok(None);
        }
        for (t, n) in &self.required_type_num {
            let cnt = members.iter().filter(|&&i| self.pool[i].base().type_name == *t).count() as f64;
            if cnt < *n {
                return Ok(None);
            }
        }
        if legend_num >= 2 {
            let has = |n: &str| members.iter().any(|&i| self.pool[i].base().name == n);
            if !(legend_num == 2 && has("ラティアス") && has("ラティオス")) {
                return Ok(None);
            }
        }
        if sim.fix
            && sim.fix_resource_mode != 0.0
            && let Some(shard) = config.candy.shard.filter(|x| *x != 0.0)
            && use_total_shard > shard
        {
            return Ok(None);
        }

        let mut help_boost_counts = [0.0_f64; 5];
        for (k, &i) in members.iter().enumerate() {
            let ty = self.pool[i].base().type_name.as_str();
            let mut names: [&str; 5] = [""; 5];
            let mut nlen = 0usize;
            for &j in members {
                let b = self.pool[j].base();
                if b.type_name == ty && !names[..nlen].contains(&b.name.as_str()) {
                    names[nlen] = b.name.as_str();
                    nlen += 1;
                }
            }
            help_boost_counts[k] = nlen as f64;
        }

        for &i in members.iter() {
            let mut p = std::mem::take(&mut self.pool[i]);
            let ctx = TeamCtx { pool: self.pool.as_slice(), members, self_idx: i };
            self.simulator.calc_status(&mut p, help_bonus_count, genki_bonus_count, Some(&ctx));
            self.pool[i] = p;
        }
        self.help_rate.calc_team_heal(&mut self.pool, members, None);

        let mut base_spd = [0.0_f64; 5];
        for (k, &i) in members.iter().enumerate() {
            base_spd[k] = self.simulator.calc_skill_per_day(&self.pool[i]);
        }
        let mut reactivate_sources: Vec<(usize, f64, f64)> = Vec::new();
        let skill_rate_map = &self.simulator.config().simulation.skill_rate;
        for (k, &i) in members.iter().enumerate() {
            let p = &self.pool[i];
            for sw in &p.skill_weight_list {
                let skill = sw.skill();
                let lv = sw.skill_lv.unwrap_or(p.fixed_skill_lv).min(skill.max_lv() as f64);
                if lv >= 1.0
                    && let Some(trials) = skill.reactivate_trials.as_ref().and_then(|v| v.get(lv as usize - 1)).copied()
                    && trials != 0.0
                {
                    let weight = sw.weight * skill_rate_map.get(&skill.name).copied().unwrap_or(1.0);
                    reactivate_sources.push((k, trials, weight));
                }
            }
        }
        let mut total_spd = base_spd;
        if !reactivate_sources.is_empty() && mlen > 1 {
            let select_rate = 1.0 / (mlen as f64 - 1.0);
            for _ in 0..10 {
                let mut next = base_spd;
                for &(e, trials, weight) in &reactivate_sources {
                    let executor_spd = total_spd[e];
                    for t in 0..mlen {
                        if e == t {
                            continue;
                        }
                        let reactivate = 1.0 - (1.0 - self.pool[members[t]].skill_rate).powf(trials);
                        next[t] += executor_spd * weight * select_rate * reactivate;
                    }
                }
                let diff = js::max_of((0..mlen).map(|k| (next[k] - total_spd[k]).abs()));
                total_spd = next;
                if diff < 1e-6 {
                    break;
                }
            }
        }

        let mut berry_energy = 0.0;
        let mut skill_energy = 0.0;
        let mut skill_shard = 0.0;
        let mut skill_candy = 0.0;
        self.add_food_num.fill(0.0);
        let mut cooking_power_up_effect_list = [0.0_f64; 21];
        let mut total_cooking_chance_effect = 0.0;
        for (k, &i) in members.iter().enumerate() {
            let mut p = std::mem::take(&mut self.pool[i]);
            let ctx = TeamCtx { pool: self.pool.as_slice(), members, self_idx: i };
            let opt = HelpOption {
                team: Some(ctx),
                box_pokemon_list: self.box_pokemon_list,
                help_boost_count: Some(help_boost_counts[k]),
                additional_skill_per_day: total_spd[k] - base_spd[k],
                ..Default::default()
            };
            let r = self.simulator.calc_help(&mut p, &opt);
            self.pool[i] = p;
            r?;
            let p = &mut self.pool[i];

            if p.day_help_rate * 100.0 < ts.require.day_help_rate || p.night_help_rate * 100.0 < ts.require.night_help_rate {
                return Ok(None);
            }
            berry_energy += p.b_ep_d * self.day_length;
            skill_energy += p.skill_energy_per_day * self.day_length;
            skill_shard += p.shard * self.day_length;
            skill_candy += p.skill_candy * self.day_length;
            for f in 0..self.food_len {
                self.add_food_num[f] += p.food_count[f];
            }
            p.shard *= self.day_length;
            p.skill_candy *= self.day_length;
            p.skill_per_day *= self.day_length;

            let skill_num = (p.skill_per_day / if p.skill().kind == SkillKind::Metronome { self.metronome_len } else { 1.0 }).floor();
            let mut j = 0.0;
            while j < skill_num {
                let slot = if ts.until_sunday && !self.cooking_timing_list.is_empty() {
                    (j / skill_num * self.cooking_timing_list.len() as f64).floor() as usize
                } else {
                    (j / skill_num * 3.0 * self.day_length).floor() as usize
                };
                if let Some(s) = cooking_power_up_effect_list.get_mut(slot) {
                    *s += p.cooking_power_up_effect;
                }
                j += 1.0;
            }
            total_cooking_chance_effect += p.cooking_chance_effect;
        }
        if let Some(nc) = &self.night_cap {
            for f in 0..self.food_len {
                self.add_food_num[f] += nc.food_count[f];
            }
        }

        if self.day_length != 1.0 {
            total_cooking_chance_effect *= self.day_length;
            for x in &mut self.add_food_num {
                *x *= self.day_length;
            }
        }
        for f in 0..self.food_len {
            self.food_num[f] = self.default_food_num[f] + self.add_food_num[f];
        }
        self.use_food_num.fill(0.0);

        let mut cooking_results: Vec<CookingResult> = Vec::new();
        let mut remain_food_energy = 0.0;
        let mut total_cooking_energy = 0.0;
        let mut selected_meals: Vec<(usize, f64, bool, usize, usize)> = Vec::new();
        let mut saved_chance: Option<Vec<f64>> = None;
        if sim.cooking_weight > 0.0 {
            let mut selected: [Option<(usize, f64, bool, usize)>; 21] = [None; 21];
            let meal_count = self.cooking_timing_list.len();
            for (count, &(week, i)) in self.cooking_timing_list.iter().enumerate() {
                let base_pot = if week == 6.0 { sim.pot_size * 2.0 } else { sim.pot_size };
                let mut pot_size = sim.event_bonus.pot.apply(
                    base_pot,
                    cooking_power_up_effect_list.get(count).copied().unwrap_or(f64::NAN),
                    sim.camp_ticket,
                );
                if count == 0 && self.initial_pot_up != 0.0 {
                    pot_size += self.initial_pot_up;
                }
                let mut best = None;
                for (ci, c) in self.target_cooking_list.iter().enumerate() {
                    let cooking = c.cooking();
                    if cooking.food_num <= pot_size && cooking.food_list.iter().all(|cf| self.food_num[cf.food] >= cf.num) {
                        for cf in &cooking.food_list {
                            self.food_num[cf.food] -= cf.num;
                            self.use_food_num[cf.food] += cf.num;
                        }
                        best = Some((ci, pot_size, week == 6.0, (week * 3.0) as usize + i));
                        break;
                    }
                }
                selected[count] = best;
            }

            let key = js::num_key(total_cooking_chance_effect);
            let chance = self.cooking_chance_cache.entry(key).or_insert_with(|| {
                if ts.until_sunday {
                    cooking::get_chance_effect_for_meals(total_cooking_chance_effect, &self.is_sunday_list, self.initial_change)
                } else {
                    cooking::get_chance_week_effect(total_cooking_chance_effect, ts.day, self.initial_change)
                }
            });
            saved_chance = Some(chance.success_probability_list.clone());

            self.remain.clear();
            for &(f, e) in &self.foods_by_energy {
                self.remain.push((f, self.food_num[f], e));
            }
            let mut remain_pos = 0usize;
            for (meal_idx, s) in selected[..meal_count].iter().enumerate() {
                let Some((ci, pot_size, sunday, index)) = *s else {
                    return Err("料理が見つかりません".into());
                };
                let c = &self.target_cooking_list[ci];
                let cooking = c.cooking();
                let mut pot_remain = pot_size - cooking.food_num;
                let prob_idx = if ts.until_sunday {
                    meal_idx
                } else if ts.day.is_none() {
                    index
                } else {
                    index % 3
                };
                selected_meals.push((ci, pot_size, sunday, index, prob_idx));
                if self.multi_day {
                    let mut add_food_power = 0.0;
                    if sim.remain_food_mode == 0.0 {
                        while pot_remain > 0.0 && remain_pos < self.remain.len() {
                            let r = &mut self.remain[remain_pos];
                            let num = js::min(pot_remain, r.1);
                            pot_remain -= num;
                            r.1 -= num;
                            add_food_power += r.2 * if Some(r.0) == self.event_food_idx { 1.5 } else { 1.0 } * num;
                            if r.1 <= 0.0 {
                                remain_pos += 1;
                            }
                        }
                    }
                    let sp = chance.success_probability_list.get(prob_idx).copied().unwrap_or(f64::NAN) * if sunday { 2.0 } else { 1.0 } + 1.0;
                    let e = (c.fix_energy + add_food_power) * sp * sim.cooking_weight;
                    cooking_results.push(CookingResult { cooking: c.index, fix_energy: c.fix_energy, energy: e, success_power: sp, add_energy: add_food_power, pot_size });
                    total_cooking_energy += e;
                } else {
                    let sp = chance.success_probability_list.get(prob_idx).copied().unwrap_or(f64::NAN) * if sunday { 2.0 } else { 1.0 } + 1.0;
                    let e = c.fix_energy * sp * sim.cooking_weight;
                    cooking_results.push(CookingResult { cooking: c.index, fix_energy: c.fix_energy, energy: e, success_power: sp, add_energy: 0.0, pot_size });
                    total_cooking_energy += e;
                }
            }
            if sim.remain_food_mode == 1.0 {
                remain_food_energy = self.remain[remain_pos..]
                    .iter()
                    .fold(0.0, |s, &(f, _, _)| s + self.food_energy_map[f].unwrap_or(0.0) * self.add_food_num[f] * sim.remain_food_rate);
            }
        }
        self.cooking_results = cooking_results;

        let field_bonus = sim.field_bonus();
        let non_cooking_energy = berry_energy + skill_energy;
        let raw_energy = non_cooking_energy + remain_food_energy + total_cooking_energy;
        let energy = raw_energy * (100.0 + field_bonus) / 100.0;
        if energy.is_nan() {
            return Err("計算ロジックに誤りが見つかりました".into());
        }

        let research_shard_rate = sim.event_bonus.research.shard;
        let research_shard_per_energy = config.research_shard_rate();
        let rrm = sim.research_rank_max;
        let (base_energy_shard, energy_shard, research_exp, today_shard, today_research_exp);
        if let Some(day) = ts.day {
            if self.multi_day {
                let avg_days = (self.day_length + 1.0) / 2.0;
                base_energy_shard = energy * avg_days * research_shard_per_energy;
                energy_shard = base_energy_shard * research_shard_rate;
                research_exp = if rrm { base_energy_shard * 0.5 } else { 0.0 };
                let before = ts.before_energy.unwrap_or(ts.daily_energy);
                let base_today_shard = (before * self.day_length.ceil() + energy * avg_days) * research_shard_per_energy;
                today_shard = base_today_shard * research_shard_rate;
                today_research_exp = if rrm { base_today_shard * 0.5 } else { 0.0 };
            } else {
                base_energy_shard = energy * (7.0 - day) * research_shard_per_energy;
                energy_shard = base_energy_shard * research_shard_rate;
                research_exp = if rrm { base_energy_shard * 0.5 } else { 0.0 };
                let daily_energy = ts.before_energy.unwrap_or(ts.daily_energy);
                let base_today_shard = (daily_energy * day + energy) * research_shard_per_energy;
                today_shard = base_today_shard * research_shard_rate;
                today_research_exp = if rrm { base_today_shard * 0.5 } else { 0.0 };
            }
        } else {
            base_energy_shard = energy * 4.0 * research_shard_per_energy;
            energy_shard = base_energy_shard * research_shard_rate;
            today_shard = energy_shard;
            research_exp = if rrm { base_energy_shard * 0.5 } else { 0.0 };
            today_research_exp = research_exp;
        }
        let shard_bonus = today_shard * shard_bonus_count * 0.06;
        let research_exp_bonus = today_research_exp * research_count * 0.09;
        let bonus_shard = shard_bonus + research_exp_bonus;
        let w = ts.score_weights;
        let rate = team_shard_rate(ts.day, research_shard_per_energy, research_shard_rate, rrm);
        let breakdown = calculate_team_score(
            w,
            non_cooking_energy,
            total_cooking_energy,
            field_bonus,
            energy_shard + research_exp + bonus_shard + skill_shard,
            skill_candy,
            rate,
            remain_food_energy,
        );
        let score = breakdown.score;

        let mut energy = energy;
        let mut raw_energy = raw_energy;
        let mut energy_shard = energy_shard;
        let mut research_exp = research_exp;
        let mut today_shard = today_shard;
        let mut today_research_exp = today_research_exp;
        let mut shard_bonus = shard_bonus;
        let mut research_exp_bonus = research_exp_bonus;
        let mut bonus_shard = bonus_shard;
        let mut breakdown = breakdown;
        let mut score = score;
        let mut remain_food_energy = remain_food_energy;

        let rank_value = if self.sort_by_energy { energy } else { score };
        if border_score >= rank_value {
            return Ok(None);
        }

        if self.allow_refine_cooking
            && sim.cooking_weight > 0.0
            && ts.search_mode == "auto"
            && ts.refine_cooking
            && selected_meals.len() > 1
            && let Some(prob_list) = &saved_chance
        {
            // 通常の献立を必ず残し、追加食材や残り食材まで計算して改善した場合だけ採用する。
            let mut stock = self.default_food_num.clone();
            for f in 0..self.food_len {
                stock[f] += self.add_food_num[f];
            }
            if let Some((alt_meals, alt_stock)) = alternative_meals(&selected_meals, &self.target_cooking_list, stock, prob_list) {
                let mut remain_list: Vec<(usize, f64, f64)> = self.foods_by_energy.iter().map(|&(f, e)| (f, alt_stock[f], e)).collect();
                let mut remain_pos = 0usize;
                let mut other_list: Vec<CookingResult> = Vec::with_capacity(alt_meals.len());
                let mut other_total = 0.0;
                for &(ci, pot_size, sunday, _index, prob_idx) in &alt_meals {
                    let c = &self.target_cooking_list[ci];
                    let cooking = c.cooking();
                    let mut pot_remain = pot_size - cooking.food_num;
                    let mut add_food_power = 0.0;
                    if self.multi_day && sim.remain_food_mode == 0.0 {
                        while pot_remain > 0.0 && remain_pos < remain_list.len() {
                            let r = &mut remain_list[remain_pos];
                            let num = js::min(pot_remain, r.1);
                            pot_remain -= num;
                            r.1 -= num;
                            add_food_power += r.2 * if Some(r.0) == self.event_food_idx { 1.5 } else { 1.0 } * num;
                            if r.1 <= 0.0 {
                                remain_pos += 1;
                            }
                        }
                    }
                    let sp = prob_list.get(prob_idx).copied().unwrap_or(f64::NAN) * if sunday { 2.0 } else { 1.0 } + 1.0;
                    let e = (c.fix_energy + add_food_power) * sp * sim.cooking_weight;
                    other_list.push(CookingResult { cooking: c.index, fix_energy: c.fix_energy, energy: e, success_power: sp, add_energy: add_food_power, pot_size });
                    other_total += e;
                }
                let other_remain = if sim.remain_food_mode == 1.0 {
                    remain_list[remain_pos..]
                        .iter()
                        .fold(0.0, |s, &(f, _, _)| s + self.food_energy_map[f].unwrap_or(0.0) * self.add_food_num[f] * sim.remain_food_rate)
                } else {
                    0.0
                };
                if other_total + other_remain > total_cooking_energy + remain_food_energy {
                    self.cooking_results = other_list;
                    total_cooking_energy = other_total;
                    remain_food_energy = other_remain;
                    self.food_num = alt_stock;
                    self.use_food_num.fill(0.0);
                    for &(ci, _, _, _, _) in &alt_meals {
                        for cf in &self.target_cooking_list[ci].cooking().food_list {
                            self.use_food_num[cf.food] += cf.num;
                        }
                    }
                    raw_energy = non_cooking_energy + remain_food_energy + total_cooking_energy;
                    energy = raw_energy * (100.0 + field_bonus) / 100.0;
                    if let Some(day) = ts.day {
                        if self.multi_day {
                            let avg_days = (self.day_length + 1.0) / 2.0;
                            let base_e = energy * avg_days * research_shard_per_energy;
                            energy_shard = base_e * research_shard_rate;
                            research_exp = if rrm { base_e * 0.5 } else { 0.0 };
                            let before = ts.before_energy.unwrap_or(ts.daily_energy);
                            let base_t = (before * self.day_length.ceil() + energy * avg_days) * research_shard_per_energy;
                            today_shard = base_t * research_shard_rate;
                            today_research_exp = if rrm { base_t * 0.5 } else { 0.0 };
                        } else {
                            let base_e = energy * (7.0 - day) * research_shard_per_energy;
                            energy_shard = base_e * research_shard_rate;
                            research_exp = if rrm { base_e * 0.5 } else { 0.0 };
                            let daily_energy = ts.before_energy.unwrap_or(ts.daily_energy);
                            let base_t = (daily_energy * day + energy) * research_shard_per_energy;
                            today_shard = base_t * research_shard_rate;
                            today_research_exp = if rrm { base_t * 0.5 } else { 0.0 };
                        }
                    } else {
                        let base_e = energy * 4.0 * research_shard_per_energy;
                        energy_shard = base_e * research_shard_rate;
                        today_shard = energy_shard;
                        research_exp = if rrm { base_e * 0.5 } else { 0.0 };
                        today_research_exp = research_exp;
                    }
                    shard_bonus = today_shard * shard_bonus_count * 0.06;
                    research_exp_bonus = today_research_exp * research_count * 0.09;
                    bonus_shard = shard_bonus + research_exp_bonus;
                    breakdown = calculate_team_score(
                        w,
                        non_cooking_energy,
                        total_cooking_energy,
                        field_bonus,
                        energy_shard + research_exp + bonus_shard + skill_shard,
                        skill_candy,
                        rate,
                        remain_food_energy,
                    );
                    score = breakdown.score;
                }
            }
        }

        let rank_value = if self.sort_by_energy { energy } else { score };
        if border_score >= rank_value {
            return Ok(None);
        }

        let mut list: Vec<TeamMember> = members
            .iter()
            .map(|&i| {
                let mut p = self.pool[i].clone();
                p.self_heal_list.clear();
                p.other_heal_list.clear();
                p.sanitize_non_finite();
                if self.day_length != 1.0 {
                    p.b_ep_d *= self.day_length;
                    p.skill_energy_per_day *= self.day_length;
                    for x in &mut p.food_count {
                        *x *= self.day_length;
                    }
                }
                let shard_bonus = p.shard
                    + if p.has_sub_skill(SubSkillKind::ShardBonus) { today_shard * 0.06 } else { 0.0 }
                    + if p.has_sub_skill(SubSkillKind::ResearchExpBonus) { today_research_exp * 0.09 } else { 0.0 };
                TeamMember::Pokemon { pokemon: Box::new(p), shard_bonus }
            })
            .collect();
        if let Some(nc) = &self.night_cap {
            let mut nc = nc.clone();
            if self.day_length != 1.0 {
                for x in &mut nc.food_count {
                    *x *= self.day_length;
                }
            }
            list.push(TeamMember::NightCapPikachu(nc));
        }

        Ok(Some(TeamResult {
            before_energy: ts.before_energy,
            energy,
            raw_energy,
            berry_energy,
            skill_energy,
            energy_shard,
            research_exp,
            shard_bonus,
            research_exp_bonus,
            bonus_shard,
            skill_shard,
            skill_candy,
            today_shard,
            today_research_exp,
            score,
            energy_score: breakdown.energy_score,
            candy_score: breakdown.candy_score,
            total_shards: breakdown.total_shards,
            shard_to_energy: breakdown.shard_to_energy,
            candy_weight: w.candy,
            shard_weight: w.shard,
            shard_bonus_count,
            research_exp_bonus_count: research_count,
            pokemon_list: list,
            use_food_num: self.use_food_num.clone(),
            add_food_num: self.add_food_num.clone(),
            default_food_num: self.default_food_num.clone(),
            food_num: self.food_num.clone(),
            cooking_power_up_effect_list: {
                let mut v = cooking_power_up_effect_list.to_vec();
                if self.initial_pot_up != 0.0 {
                    v[0] += self.initial_pot_up;
                }
                v
            },
            remain_food_energy,
            cooking_list: self.cooking_results.clone(),
        }))
    }
}

fn day_multiplier(day: Option<f64>) -> f64 {
    day.map_or(4.0, |d| 7.0 - d)
}

/// 全候補共通の換算率。編成で変わるサブスキルとスキルは分母に含めない。
pub fn team_shard_rate(day: Option<f64>, shard_per_energy: f64, event_rate: f64, rank_max: bool) -> f64 {
    day_multiplier(day) * shard_per_energy * (event_rate + if rank_max { 0.5 } else { 0.0 })
}

struct TeamScoreBreakdown {
    score: f64,
    energy_score: f64,
    candy_score: f64,
    total_shards: f64,
    shard_to_energy: f64,
}

fn calculate_team_score(
    weights: TeamScoreWeights,
    non_cooking_energy: f64,
    cooking_energy: f64,
    field_bonus: f64,
    total_shards: f64,
    skill_candy: f64,
    rate: f64,
    remain_food_energy: f64,
) -> TeamScoreBreakdown {
    let cooking_score = (cooking_energy + remain_food_energy) * weights.cooking;
    let candy_score = skill_candy * weights.candy;
    let energy_score = ((non_cooking_energy * weights.energy + cooking_score) * (100.0 + field_bonus)) / 100.0 + candy_score;
    // リサーチ報酬がゼロでも、スキルで得たかけらは比較できるようにする。
    let shard_to_energy = if rate > 0.0 { 1.0 / rate } else { 1.0 };
    let score = energy_score * (1.0 - weights.shard) + total_shards * shard_to_energy * weights.shard;
    TeamScoreBreakdown { score, energy_score, candy_score, total_shards, shard_to_energy }
}

/// 本家 `models/simulation/team-meals.ts` の `alternativeMeals`
/// 鍋容量と大成功倍率はチーム計算で確定済み。残り食材の異なる献立を最大12件残す。
fn alternative_meals(
    original: &[(usize, f64, bool, usize, usize)],
    recipes: &[EvaluatedCooking],
    stock: Vec<f64>,
    prob_list: &[f64],
) -> Option<(Vec<(usize, f64, bool, usize, usize)>, Vec<f64>)> {
    struct Plan {
        meals: Vec<(usize, f64, bool, usize, usize)>,
        stock: Vec<f64>,
        energy: f64,
    }
    let mut plans = vec![Plan { meals: Vec::with_capacity(original.len()), stock, energy: 0.0 }];
    for &(_orig_ci, pot_size, sunday, index, prob_idx) in original {
        let mut next: HashMap<Vec<u64>, Plan> = HashMap::new();
        let rate = prob_list.get(prob_idx).copied().unwrap_or(f64::NAN) * if sunday { 2.0 } else { 1.0 } + 1.0;
        for plan in &plans {
            for (ci, c) in recipes.iter().enumerate() {
                let cooking = c.cooking();
                if cooking.food_num > pot_size || !cooking.food_list.iter().all(|f| plan.stock[f.food] >= f.num) {
                    continue;
                }
                let mut left = plan.stock.clone();
                for f in &cooking.food_list {
                    left[f.food] -= f.num;
                }
                let energy = plan.energy + c.fix_energy * rate;
                let key: Vec<u64> = left.iter().map(|&v| if v == 0.0 { 0.0_f64.to_bits() } else { v.to_bits() }).collect();
                if next.get(&key).is_some_and(|p| p.energy >= energy) {
                    continue;
                }
                let mut meals = plan.meals.clone();
                meals.push((ci, pot_size, sunday, index, prob_idx));
                next.insert(key, Plan { meals, stock: left, energy });
            }
        }
        let mut list: Vec<Plan> = next.into_values().collect();
        list.sort_by(|a, b| b.energy.total_cmp(&a.energy));
        list.truncate(12);
        plans = list;
        if plans.is_empty() {
            return None;
        }
    }
    let best = plans.into_iter().next()?;
    Some((best.meals, best.stock))
}

/// 本家 team-simulator の 'simulate'(Worker 1つ分)
pub fn simulate_team(input: &TeamInput, progress: &(dyn Fn(usize) + Sync)) -> Result<Vec<TeamResult>, String> {
    let sort_by_energy = input.config.team_simulation.sort_by_energy;
    let mut best_result: Vec<TeamResult> = Vec::new();
    let mut border_score = -1.0_f64;

    let pool: Vec<SimPokemon> = input.fixed_pokemon_list.iter().chain(input.target_pokemon_list).cloned().collect();
    let target_offset = input.fixed_pokemon_list.len();
    let fixed_combination_list = build_fixed_combinations(input.fixed_pokemon_list);
    let target_scores: Vec<f64> = input.target_pokemon_list.iter().map(|p| p.score).collect();

    let mut env = TeamEvalEnv::new(input.config, pool, input.box_pokemon_list);
    let mut count = 0usize;

    for fixed in &fixed_combination_list {
        let _fixed_about: f64 = fixed.iter().fold(0.0, |a, &i| a + env.pool[i].score);
        let mut members: Vec<usize> = Vec::with_capacity(5);
        let mut err: Option<String> = None;

        for_each_combination(input.pickup, input.target_num, &input.top_list, &target_scores, |combination, _about| {
            if err.is_some() {
                return;
            }
            members.clear();
            members.extend_from_slice(fixed);
            members.extend(combination.iter().map(|&i| i + target_offset));
            match env.evaluate_members(&members, border_score) {
                Ok(Some(res)) => {
                    insert_top_k(&mut best_result, res, 10, sort_by_energy);
                    if best_result.len() >= 10 {
                        let last = &best_result[best_result.len() - 1];
                        border_score = if sort_by_energy { last.energy } else { last.score };
                    }
                }
                Ok(None) => {}
                Err(e) => err = Some(e),
            }
            count += 1;
            if count.is_multiple_of(1000) {
                progress(1000);
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
    }
    progress(count % 1000);
    Ok(best_result)
}

fn build_fixed_combinations(fixed_pokemon_list: &[SimPokemon]) -> Vec<Vec<usize>> {
    let mut box_no_map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, p) in fixed_pokemon_list.iter().enumerate() {
        box_no_map.entry(p.box_index().unwrap_or(usize::MAX)).or_default().push(i);
    }
    let mut fixed_combination_list: Vec<Vec<usize>> = vec![vec![]];
    for combination in box_no_map.values() {
        let mut next = Vec::new();
        for fc in &fixed_combination_list {
            for &p in combination {
                let mut c = fc.clone();
                c.push(p);
                next.push(c);
            }
        }
        fixed_combination_list = next;
    }
    fixed_combination_list
}

fn insert_top_k(list: &mut Vec<TeamResult>, item: TeamResult, keep_n: usize, sort_by_energy: bool) {
    list.push(item);
    if sort_by_energy {
        list.sort_by(|a, b| js::cmp_num(b.energy, a.energy).then_with(|| js::cmp_num(b.score, a.score)));
    } else {
        list.sort_by(|a, b| js::cmp_num(b.score, a.score));
    }
    list.truncate(keep_n);
}

/// 画面から指定するチームシミュレーションの条件(本家 simulation.vue)
#[derive(Debug, Clone)]
pub struct TeamSimulationRequest {
    /// 曜日(0:月曜～6:日曜)、None は1週間
    pub target_day: Option<f64>,
    /// 指定曜日から日曜終了までの残り期間を通しで計算するか(false は従来どおり1日のみ)
    pub until_sunday: bool,
    /// 何時間分を計算するか(1日モードは 24 が1日すべて、週末までモードは残り日数×24)
    pub target_hour: f64,
    /// 初期の料理チャンス(%)
    pub initial_cooking_change: f64,
    pub initial_cooking_power_up: f64,
    pub before_energy: f64,
}

/// チームシミュレーション全体の結果
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TeamSimulationResult {
    pub target_day: Option<f64>,
    pub team_list: Vec<TeamResult>,
}

struct ScaledProgress<'a> {
    inner: &'a dyn crate::evaluate_table::Progress,
    start: f64,
    span: f64,
}

impl crate::evaluate_table::Progress for ScaledProgress<'_> {
    fn set(&self, value: f64, message: &str) {
        let v = (self.start + value.clamp(0.0, 1.0) * self.span).clamp(0.0, 1.0);
        self.inner.set(v, message);
    }
}

fn tmp_evaluate_table_config(config: &Config) -> Config {
    let mut c = config.clone();
    // 簡易診断は設定画面の選択状態にかかわらず、常にグラフの5レベルを計算する
    c.tmp_evaluate.level_list = [(10, false), (25, false), (30, true), (50, true), (60, true), (70, true), (80, true)].into_iter().collect();
    c
}

fn tmp_evaluate_box_config(mut c: Config, with_mint: bool) -> Config {
    c.select_evaluate = c.tmp_evaluate.clone();
    c.sleep_time = c.tmp_evaluate.sleep_time.unwrap_or(c.sleep_time);
    c.check_freq = c.tmp_evaluate.check_freq.unwrap_or(c.check_freq);
    c.worker_num = c.tmp_evaluate.worker_num.unwrap_or(c.worker_num);
    c.pure_mint = with_mint;
    c.pure_mint_nature = Some("がんばりや".to_string());
    c
}

/// 簡易診断(本家 `pages/tmp-evaluate.vue` の `evaluate()`)。簡易診断表を作り、入力した個体だけを概算する
pub fn simulate_tmp_evaluate(config: &Config, pokemon: &BoxPokemon, with_mint: bool, progress: &dyn crate::evaluate_table::Progress) -> Result<BoxResult, String> {
    let tc = tmp_evaluate_table_config(config);
    let table = crate::evaluate_table::simulate_temporary(&tc, &pokemon.name, progress)?;
    let c = tmp_evaluate_box_config(tc, with_mint);
    progress.set(0.9, "選択したポケモンを評価しています…");
    let result = simulate_box(&c, std::slice::from_ref(pokemon), Some(&table), false)?;
    result.into_iter().next().ok_or_else(|| "評価できませんでした".to_string())
}

/// 2個体のA/B比較。同じポケモン種の場合は簡易診断表の生成を1回で済ませる
pub fn simulate_tmp_compare(
    config: &Config,
    pokemon_a: &BoxPokemon,
    mint_a: bool,
    pokemon_b: &BoxPokemon,
    mint_b: bool,
    progress: &dyn crate::evaluate_table::Progress,
) -> Result<(BoxResult, BoxResult), String> {
    if pokemon_a.name == pokemon_b.name {
        let tc = tmp_evaluate_table_config(config);
        let table = crate::evaluate_table::simulate_temporary(&tc, &pokemon_a.name, &ScaledProgress { inner: progress, start: 0.0, span: 0.85 })?;
        progress.set(0.9, "個体A・個体Bを評価しています…");
        let ca = tmp_evaluate_box_config(tc.clone(), mint_a);
        let a = simulate_box(&ca, std::slice::from_ref(pokemon_a), Some(&table), false)?
            .into_iter()
            .next()
            .ok_or_else(|| "個体Aを評価できませんでした".to_string())?;
        let cb = tmp_evaluate_box_config(tc, mint_b);
        let b = simulate_box(&cb, std::slice::from_ref(pokemon_b), Some(&table), false)?
            .into_iter()
            .next()
            .ok_or_else(|| "個体Bを評価できませんでした".to_string())?;
        progress.set(1.0, "");
        Ok((a, b))
    } else {
        let a = simulate_tmp_evaluate(config, pokemon_a, mint_a, &ScaledProgress { inner: progress, start: 0.0, span: 0.5 })?;
        let b = simulate_tmp_evaluate(config, pokemon_b, mint_b, &ScaledProgress { inner: progress, start: 0.5, span: 0.5 })?;
        progress.set(1.0, "");
        Ok((a, b))
    }
}

/// ボックス概算(本家 `PokemonBox.simulation` の basic → assist)
pub fn simulate_box(config: &Config, box_list: &[BoxPokemon], evaluate_table: Option<&EvaluateTable>, with_assist: bool) -> Result<Vec<BoxResult>, String> {
    let overlay = match evaluate_table {
        Some(table) if config.kaihou_evaluate => Some(crate::evaluate_table::build_kaihou_overlay(config, box_list, table)?),
        _ => None,
    };
    let n = config.thread_num();
    let chunks: Vec<Vec<BoxResult>> = (0..n)
        .into_par_iter()
        .map(|i| {
            let s = box_list.len() * i / n;
            let e = box_list.len() * (i + 1) / n;
            BoxSimulator::new(config.clone()).basic_with_overlay(&box_list[s..e], evaluate_table, overlay.as_ref())
        })
        .collect::<Result<_, _>>()?;
    let basic: Vec<BoxResult> = chunks.into_iter().flatten().collect();
    if !with_assist {
        return Ok(basic);
    }
    let len = basic.len();
    let out: Vec<Vec<BoxResult>> = (0..n)
        .into_par_iter()
        .map(|i| {
            let s = len * i / n;
            let e = len * (i + 1) / n;
            BoxSimulator::new(config.clone()).assist(&basic, s..e)
        })
        .collect();
    Ok(out.into_iter().flatten().collect())
}

/// チーム条件「ヒーラー必須」の対象ポケモンか（ピンプク系を除くげんきオールS持ち）
fn is_team_healer(p: &SimPokemon) -> bool {
    p.skill().kind == SkillKind::GenkiAllS
        && !matches!(p.base().name.as_str(), "ピンプク" | "ラッキー" | "ハピナス")
}

fn pick_candidates(
    pokemon_list: &[BoxResult],
    ts: &crate::config::TeamSimulationConfig,
    mode: f64,
) -> (Vec<SimPokemon>, Vec<SimPokemon>, Vec<SimPokemon>) {
    let fixed: Vec<SimPokemon> =
        pokemon_list.iter().filter(|x| x.pokemon.box_pokemon.as_ref().and_then(|b| b.fix) == Some(1.0)).map(|x| x.pokemon.clone()).collect();
    let mut rest: Vec<SimPokemon> =
        pokemon_list.iter().filter(|x| x.pokemon.box_pokemon.as_ref().and_then(|b| b.fix).is_none()).map(|x| x.pokemon.clone()).collect();
    let mut targets: Vec<SimPokemon> = Vec::new();
    let mut take = |rest: &mut Vec<SimPokemon>, key: fn(&SimPokemon) -> f64, n: f64| {
        rest.sort_by(|a, b| js::cmp_num(key(b), key(a)));
        let n = (n.max(0.0) as usize).min(rest.len());
        targets.extend(rest.drain(..n));
    };
    if mode != 2.0 {
        take(&mut rest, |p| p.b_ep_d, ts.max_rank_berry);
        take(&mut rest, |p| p.f_ep_d, ts.max_rank_food);
    } else {
        take(&mut rest, |p| p.f_ep_d, ts.max_rank_food + ts.max_rank_berry);
    }
    take(&mut rest, |p| p.score, ts.max_rank_all);
    take(&mut rest, |p| p.energy_per_day, ts.max_rank_not_support);
    (fixed, targets, rest)
}

fn same_variant(a: &SimPokemon, b: &SimPokemon) -> bool {
    a.box_index() == b.box_index()
        && a.bag_over_operation == b.bag_over_operation
        && a.base == b.base
        && a.lv == b.lv
        && a.fixed_skill_lv == b.fixed_skill_lv
        && a.sub_skill_mask == b.sub_skill_mask
        && a.sleep_time == b.sleep_time
}

/// 育成前候補 `cur` が、同一個体の育成後候補 `upg` に完全支配されているか判定する。
/// リソース無制限・同種・同食材構成・サブスキル包含・全基礎性能で `upg >= cur` なら、
/// どのチームに入れても `cur` が `upg` を上回ることは数学的にないため安全に枝刈りできる。
fn is_dominated_by(cur: &SimPokemon, upg: &SimPokemon) -> bool {
    if cur.box_index().is_none() || cur.box_index() != upg.box_index() {
        return false;
    }
    if upg.use_candy > 0.0 || upg.use_shard > 0.0 {
        return false;
    }
    if cur.base != upg.base || cur.bag_over_operation != upg.bag_over_operation {
        return false;
    }
    if cur.food_list.len() != upg.food_list.len() {
        return false;
    }
    for (cf, uf) in cur.food_list.iter().zip(&upg.food_list) {
        if cf.food != uf.food || uf.num < cf.num {
            return false;
        }
    }
    if (upg.sub_skill_mask & cur.sub_skill_mask) != cur.sub_skill_mask {
        return false;
    }
    upg.lv >= cur.lv
        && upg.fixed_skill_lv >= cur.fixed_skill_lv
        && upg.speed <= cur.speed
        && upg.berry_energy >= cur.berry_energy
        && upg.berry_num >= cur.berry_num
        && upg.food_rate >= cur.food_rate
        && upg.skill_rate >= cur.skill_rate
        && upg.ceil_skill_rate >= cur.ceil_skill_rate
        && upg.bag >= cur.bag
        && upg.morning_heal_genki >= cur.morning_heal_genki
        && upg.self_heal >= cur.self_heal
        && upg.other_heal >= cur.other_heal
        && upg.score >= cur.score
        && upg.energy_per_day >= cur.energy_per_day
        && upg.b_ep_d >= cur.b_ep_d
        && upg.f_ep_d >= cur.f_ep_d
}

#[derive(Debug, Clone)]
struct CandidateGroup {
    /// `pool` 内のインデックス列（`score` 降順）
    variants: Vec<usize>,
    max_score: f64,
    has_healer: bool,
    has_sleep_exp: bool,
    is_berry: bool,
    is_food: bool,
    is_skill: bool,
    type_mask: u32,
    has_changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TeamKey {
    len: u8,
    ids: [usize; 5],
}

impl TeamKey {
    fn from_members(members: &[usize]) -> Self {
        let mut ids = [0usize; 5];
        let len = members.len().min(5);
        ids[..len].copy_from_slice(&members[..len]);
        ids[..len].sort_unstable();
        Self { len: len as u8, ids }
    }
}

fn type_bit(type_name: &str) -> u32 {
    const TYPES: [&str; 18] = [
        "ノーマル", "ほのお", "みず", "でんき", "くさ", "こおり", "かくとう", "どく", "じめん",
        "ひこう", "エスパー", "むし", "いわ", "ゴースト", "ドラゴン", "あく", "はがね", "フェアリー",
    ];
    TYPES.iter().position(|&t| t == type_name).map(|i| 1u32 << i).unwrap_or(0)
}

#[inline]
fn f64_to_atomic_bits(v: f64) -> u64 {
    if v.is_finite() && v > 0.0 {
        v.to_bits()
    } else {
        0
    }
}

#[inline]
fn atomic_bits_to_f64(bits: u64) -> f64 {
    if bits == 0 {
        -1.0
    } else {
        f64::from_bits(bits)
    }
}

#[inline]
fn update_global_border(global: &AtomicU64, value: f64) {
    let bits = f64_to_atomic_bits(value);
    if bits > 0 {
        global.fetch_max(bits, Ordering::Relaxed);
    }
}

fn rank_of(r: &TeamResult, sort_by_energy: bool) -> f64 {
    if sort_by_energy { r.energy } else { r.score }
}

fn insert_top_k_dedup(
    list: &mut Vec<(TeamKey, TeamResult)>,
    key: TeamKey,
    item: TeamResult,
    keep_n: usize,
    sort_by_energy: bool,
) {
    if let Some(existing) = list.iter_mut().find(|(k, _)| *k == key) {
        if rank_of(&item, sort_by_energy) > rank_of(&existing.1, sort_by_energy) {
            existing.1 = item;
        }
    } else {
        list.push((key, item));
    }
    if sort_by_energy {
        list.sort_by(|a, b| js::cmp_num(b.1.energy, a.1.energy).then_with(|| js::cmp_num(b.1.score, a.1.score)));
    } else {
        list.sort_by(|a, b| js::cmp_num(b.1.score, a.1.score));
    }
    list.truncate(keep_n);
}

struct GroupSearchPlan {
    groups: Vec<CandidateGroup>,
    /// `suffix_top_sum[g][r]` = グループ `g..` から `r` 個選んだときの `max_score` 合計の最大値
    suffix_top_sum: Vec<[f64; 6]>,
    suffix_healer: Vec<bool>,
    suffix_sleep: Vec<usize>,
    suffix_berry: Vec<usize>,
    suffix_food: Vec<usize>,
    suffix_skill: Vec<usize>,
    suffix_type_mask: Vec<u32>,
    suffix_changed: Vec<bool>,
    req_healer: bool,
    req_sleep: usize,
    req_berry: usize,
    req_food: usize,
    req_skill: usize,
    req_type_mask: u32,
}

impl GroupSearchPlan {
    fn build(
        pool: &[SimPokemon],
        target_offset: usize,
        config: &Config,
        changed_target_flags: Option<&[bool]>,
    ) -> Self {
        let mut by_box: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut unboxed: Vec<Vec<usize>> = Vec::new();
        for idx in target_offset..pool.len() {
            if let Some(bidx) = pool[idx].box_index() {
                by_box.entry(bidx).or_default().push(idx);
            } else {
                unboxed.push(vec![idx]);
            }
        }
        let mut groups: Vec<CandidateGroup> = by_box
            .into_values()
            .chain(unboxed)
            .map(|mut variants| {
                variants.sort_by(|&a, &b| js::cmp_num(pool[b].score, pool[a].score).then_with(|| a.cmp(&b)));
                let max_score = variants.iter().map(|&i| pool[i].score).fold(f64::NEG_INFINITY, js::max);
                let has_healer = variants.iter().any(|&i| is_team_healer(&pool[i]));
                let has_sleep_exp = variants.iter().any(|&i| pool[i].has_sub_skill(SubSkillKind::SleepExpBonus));
                let is_berry = variants.iter().any(|&i| pool[i].base().specialty == Specialty::Berry);
                let is_food = variants.iter().any(|&i| pool[i].base().specialty == Specialty::Food);
                let is_skill = variants.iter().any(|&i| pool[i].base().specialty == Specialty::Skill);
                let type_mask = variants.iter().fold(0u32, |m, &i| m | type_bit(&pool[i].base().type_name));
                let has_changed = changed_target_flags.is_some_and(|flags| {
                    variants.iter().any(|&i| flags.get(i - target_offset).copied().unwrap_or(false))
                });
                CandidateGroup {
                    variants,
                    max_score,
                    has_healer,
                    has_sleep_exp,
                    is_berry,
                    is_food,
                    is_skill,
                    type_mask,
                    has_changed,
                }
            })
            .collect();
        groups.sort_by(|a, b| js::cmp_num(b.max_score, a.max_score));

        let g_len = groups.len();
        let mut suffix_top_sum = vec![[0.0_f64; 6]; g_len + 1];
        for g in 0..g_len {
            let mut sum = 0.0;
            for r in 1..=5 {
                if g + r - 1 < g_len {
                    sum += groups[g + r - 1].max_score;
                }
                suffix_top_sum[g][r] = sum;
            }
        }
        let mut suffix_healer = vec![false; g_len + 1];
        let mut suffix_sleep = vec![0usize; g_len + 1];
        let mut suffix_berry = vec![0usize; g_len + 1];
        let mut suffix_food = vec![0usize; g_len + 1];
        let mut suffix_skill = vec![0usize; g_len + 1];
        let mut suffix_type_mask = vec![0u32; g_len + 1];
        let mut suffix_changed = vec![false; g_len + 1];
        for g in (0..g_len).rev() {
            let grp = &groups[g];
            suffix_healer[g] = suffix_healer[g + 1] || grp.has_healer;
            suffix_sleep[g] = suffix_sleep[g + 1] + grp.has_sleep_exp as usize;
            suffix_berry[g] = suffix_berry[g + 1] + grp.is_berry as usize;
            suffix_food[g] = suffix_food[g + 1] + grp.is_food as usize;
            suffix_skill[g] = suffix_skill[g + 1] + grp.is_skill as usize;
            suffix_type_mask[g] = suffix_type_mask[g + 1] | grp.type_mask;
            suffix_changed[g] = suffix_changed[g + 1] || grp.has_changed;
        }

        let req = &config.team_simulation.require;
        let req_type_mask = req
            .type_num
            .iter()
            .filter(|(_, n)| **n > 0.0)
            .fold(0u32, |m, (t, _)| m | type_bit(t));

        Self {
            groups,
            suffix_top_sum,
            suffix_healer,
            suffix_sleep,
            suffix_berry,
            suffix_food,
            suffix_skill,
            suffix_type_mask,
            suffix_changed,
            req_healer: req.healer,
            req_sleep: req.suimin_exp.max(0.0).ceil() as usize,
            req_berry: req.specialty_num.get("きのみ").copied().unwrap_or(0.0).max(0.0).ceil() as usize,
            req_food: req.specialty_num.get("食材").copied().unwrap_or(0.0).max(0.0).ceil() as usize,
            req_skill: req.specialty_num.get("スキル").copied().unwrap_or(0.0).max(0.0).ceil() as usize,
            req_type_mask,
        }
    }
}

/// 外部キャッシュのシードチームが現在の固定枠制約を満たすか検証し、
/// `[fixed_comb..., target_members...]` の順に正規化して返す。
fn normalize_external_seed(
    seed: &[usize],
    fixed_combinations: &[Vec<usize>],
    target_offset: usize,
    pickup: usize,
) -> Option<(Vec<usize>, usize)> {
    if seed.len() > 5 {
        return None;
    }
    for fc in fixed_combinations {
        if seed.len() != fc.len() + pickup {
            continue;
        }
        if !fc.iter().all(|f| seed.contains(f)) {
            continue;
        }
        let mut rest: Vec<usize> = seed.iter().copied().filter(|idx| !fc.contains(idx)).collect();
        if rest.len() != pickup || rest.iter().any(|&idx| idx < target_offset) {
            continue;
        }
        let mut normalized = Vec::with_capacity(seed.len());
        normalized.extend_from_slice(fc);
        normalized.append(&mut rest);
        return Some((normalized, fc.len()));
    }
    None
}

/// 探索開始前の高速な初期解探索（局所探索 + キャッシュシード評価）で `global_border` を一気に引き上げる
fn run_initial_seeds(
    config: &Config,
    pool: &[SimPokemon],
    fixed_combinations: &[Vec<usize>],
    target_offset: usize,
    plan: &GroupSearchPlan,
    pickup: usize,
    keep_n: usize,
    box_list: &[BoxPokemon],
    external_seed_members: &[Vec<usize>],
    global_border: &AtomicU64,
) -> Result<Vec<(TeamKey, TeamResult)>, String> {
    let sort_by_energy = config.team_simulation.sort_by_energy;
    let mut env = TeamEvalEnv::new(config, pool.to_vec(), box_list);
    env.allow_refine_cooking = false;
    let mut best: Vec<(TeamKey, TeamResult)> = Vec::new();
    let mut local_border = atomic_bits_to_f64(global_border.load(Ordering::Relaxed));

    let eval_and_record = |env: &mut TeamEvalEnv,
                           members: &[usize],
                           fixed_len: usize,
                           best: &mut Vec<(TeamKey, TeamResult)>,
                           local_border: &mut f64|
     -> Result<Option<f64>, String> {
        let mut ordered = members.to_vec();
        ordered[fixed_len..].sort_by(|&a, &b| js::cmp_num(env.pool[b].score, env.pool[a].score).then_with(|| a.cmp(&b)));
        let key = TeamKey::from_members(&ordered);
        if let Some(res) = env.evaluate_members(&ordered, *local_border)? {
            let rv = rank_of(&res, sort_by_energy);
            insert_top_k_dedup(best, key, res, keep_n, sort_by_energy);
            if best.len() >= keep_n {
                *local_border = rank_of(&best[best.len() - 1].1, sort_by_energy);
                update_global_border(global_border, *local_border);
            }
            return Ok(Some(rv));
        }
        Ok(None)
    };

    // 1. 外部キャッシュから渡されたシードチームを優先評価（現在の固定枠を満たすもののみ）
    for seed in external_seed_members {
        if let Some((normalized, fixed_len)) = normalize_external_seed(seed, fixed_combinations, target_offset, pickup) {
            let _ = eval_and_record(&mut env, &normalized, fixed_len, &mut best, &mut local_border)?;
        }
    }

    // 2. グループ上位からの初期シード + 1匹入れ替え山登り（軽量: 高々数百回評価）
    if pickup > 0 && plan.groups.len() >= pickup {
        let g_len = plan.groups.len();
        let search_width = g_len.min(25);
        for fixed in fixed_combinations.iter().take(2) {
            let fixed_len = fixed.len();
            // シードA: スコア上位 pickup グループ
            let mut starts: Vec<Vec<usize>> = vec![(0..pickup).collect()];
            // シードB: ヒーラー先頭 + スコア上位
            if let Some(h_idx) = plan.groups.iter().position(|g| g.has_healer)
                && h_idx >= pickup
            {
                let mut s: Vec<usize> = (0..pickup - 1).collect();
                s.push(h_idx);
                starts.push(s);
            }

            for mut cur_groups in starts {
                let mut members: Vec<usize> = Vec::with_capacity(5);
                let mut cur_val = -1.0_f64;
                members.clear();
                members.extend_from_slice(fixed);
                for &g in &cur_groups {
                    members.push(plan.groups[g].variants[0]);
                }
                if let Some(v) = eval_and_record(&mut env, &members, fixed_len, &mut best, &mut local_border)? {
                    cur_val = v;
                }
                // 2ラウンドの1匹入れ替え山登り
                for _ in 0..2 {
                    let mut improved = false;
                    for slot in 0..pickup {
                        let orig_g = cur_groups[slot];
                        let mut best_g = orig_g;
                        for cand_g in 0..search_width {
                            if cur_groups.contains(&cand_g) {
                                continue;
                            }
                            cur_groups[slot] = cand_g;
                            members.clear();
                            members.extend_from_slice(fixed);
                            for &g in &cur_groups {
                                members.push(plan.groups[g].variants[0]);
                            }
                            if let Some(v) = eval_and_record(&mut env, &members, fixed_len, &mut best, &mut local_border)?
                                && v > cur_val
                            {
                                cur_val = v;
                                best_g = cand_g;
                                improved = true;
                            }
                        }
                        cur_groups[slot] = best_g;
                    }
                    if !improved {
                        break;
                    }
                }
            }
        }
    }

    Ok(best)
}

/// グループ単位の真の分枝限定法 (Branch & Bound) による並列チーム探索。
/// `changed_target_flags` が `Some` の場合は、変更フラグが立っているターゲットを少なくとも1匹含むチームだけを探索する。
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_teams_bnb(
    config: &Config,
    fixed: &[SimPokemon],
    targets: &[SimPokemon],
    box_list: &[BoxPokemon],
    pickup: usize,
    keep_n: usize,
    changed_target_flags: Option<&[bool]>,
    external_seed_members: &[Vec<usize>],
    initial_border: f64,
    progress: &(dyn Fn(f64) + Sync),
) -> Result<Vec<TeamResult>, String> {
    let pool: Vec<SimPokemon> = fixed.iter().chain(targets).cloned().collect();
    let target_offset = fixed.len();
    let fixed_combinations = build_fixed_combinations(fixed);
    let plan = GroupSearchPlan::build(&pool, target_offset, config, changed_target_flags);
    let g_len = plan.groups.len();
    let sort_by_energy = config.team_simulation.sort_by_energy;

    if g_len < pickup {
        return Ok(Vec::new());
    }

    let should_refine = config.simulation.cooking_weight > 0.0
        && config.team_simulation.search_mode == "auto"
        && config.team_simulation.refine_cooking;
    let search_keep_n = if should_refine { keep_n.max(128) } else { keep_n };
    let loop_initial_border = if should_refine { -1.0 } else { initial_border };
    let global_border = AtomicU64::new(f64_to_atomic_bits(loop_initial_border));

    // 初期解探索（差分モードでないとき、または外部シードがあるときに実行）
    let seed_results = if changed_target_flags.is_none() {
        run_initial_seeds(
            config,
            &pool,
            &fixed_combinations,
            target_offset,
            &plan,
            pickup,
            search_keep_n,
            box_list,
            external_seed_members,
            &global_border,
        )?
    } else {
        Vec::new()
    };

    // 先頭グループごとに組み合わせ見積もりでワーカーへ分配
    let worker_num = config.thread_num().max(1);
    let mut worker_tops: Vec<(f64, Vec<usize>)> = vec![(0.0, Vec::new()); worker_num];
    if pickup == 0 {
        worker_tops[0].0 = 1.0;
        worker_tops[0].1.push(0);
    } else {
        for g0 in 0..=(g_len - pickup) {
            let mut size = plan.groups[g0].variants.len() as f64;
            for j in 1..pickup {
                size *= (g_len - g0 - j) as f64;
                size /= j as f64;
            }
            if let Some(min) = worker_tops.iter_mut().min_by(|a, b| js::cmp_num(a.0, b.0)) {
                min.0 += size;
                min.1.push(g0);
            }
        }
    }

    let total_groups = (g_len.saturating_sub(pickup) + 1).max(1) * fixed_combinations.len().max(1);
    let done_groups = AtomicUsize::new(0);

    let per_worker: Vec<Vec<(TeamKey, TeamResult)>> = worker_tops
        .into_par_iter()
        .filter(|(_, tops)| !tops.is_empty())
        .map(|(_, top_groups)| -> Result<Vec<(TeamKey, TeamResult)>, String> {
            let mut env = TeamEvalEnv::new(config, pool.clone(), box_list);
            env.allow_refine_cooking = false;
            // 個体の概算スコア合計は実際の編成スコアの上限ではないため打ち切らない(本家仕様)。
            let use_score_bound = false;
            let day_length = env.day_length;
            let mut local_best: Vec<(TeamKey, TeamResult)> = Vec::new();
            let mut local_border = atomic_bits_to_f64(global_border.load(Ordering::Relaxed));
            let mut members_buf: Vec<usize> = Vec::with_capacity(5);
            let mut eval_tick = 0usize;

            for fixed_comb in &fixed_combinations {
                let fixed_about: f64 = fixed_comb.iter().fold(0.0, |a, &i| a + env.pool[i].score);
                let f_healer = fixed_comb.iter().any(|&i| is_team_healer(&env.pool[i]));
                let f_sleep = fixed_comb.iter().filter(|&&i| env.pool[i].has_sub_skill(SubSkillKind::SleepExpBonus)).count();
                let f_berry = fixed_comb.iter().filter(|&&i| env.pool[i].base().specialty == Specialty::Berry).count();
                let f_food = fixed_comb.iter().filter(|&&i| env.pool[i].base().specialty == Specialty::Food).count();
                let f_skill = fixed_comb.iter().filter(|&&i| env.pool[i].base().specialty == Specialty::Skill).count();
                let f_type_mask = fixed_comb.iter().fold(0u32, |m, &i| m | type_bit(&env.pool[i].base().type_name));

                if pickup == 0 {
                    if changed_target_flags.is_none() {
                        if let Some(res) = env.evaluate_members(fixed_comb, local_border)? {
                            let key = TeamKey::from_members(fixed_comb);
                            insert_top_k_dedup(&mut local_best, key, res, search_keep_n, sort_by_energy);
                            if local_best.len() >= search_keep_n {
                                local_border = local_border.max(rank_of(&local_best[local_best.len() - 1].1, sort_by_energy));
                                update_global_border(&global_border, local_border);
                            }
                        }
                    }
                    let d = done_groups.fetch_add(1, Ordering::Relaxed) + 1;
                    progress(1.0 / 9.0 + (d as f64 / total_groups as f64).min(1.0) * 8.0 / 9.0);
                    continue;
                }

                struct DfsState<'env, 'b> {
                    plan: &'b GroupSearchPlan,
                    env: &'b mut TeamEvalEnv<'env>,
                    global_border: &'b AtomicU64,
                    local_best: &'b mut Vec<(TeamKey, TeamResult)>,
                    local_border: f64,
                    members_buf: &'b mut Vec<usize>,
                    fixed_comb: &'b [usize],
                    fixed_about: f64,
                    pickup: usize,
                    keep_n: usize,
                    sort_by_energy: bool,
                    use_score_bound: bool,
                    day_length: f64,
                    target_offset: usize,
                    changed_flags: Option<&'b [bool]>,
                    eval_tick: usize,
                    chosen: [usize; 5],
                }

                #[allow(clippy::too_many_arguments)]
                fn dfs(
                    st: &mut DfsState<'_, '_>,
                    depth: usize,
                    start_g: usize,
                    cur_about: f64,
                    has_healer: bool,
                    sleep: usize,
                    berry: usize,
                    food: usize,
                    skill: usize,
                    tmask: u32,
                    hit_changed: bool,
                ) -> Result<(), String> {
                    let rem = st.pickup - depth;
                    if rem == 0 {
                        if st.changed_flags.is_some() && !hit_changed {
                            return Ok(());
                        }
                        st.eval_tick += 1;
                        if st.eval_tick.is_multiple_of(64) {
                            let gb = atomic_bits_to_f64(st.global_border.load(Ordering::Relaxed));
                            if gb > st.local_border {
                                st.local_border = gb;
                            }
                        }
                        if st.use_score_bound && (cur_about + st.fixed_about) * st.day_length < st.local_border {
                            return Ok(());
                        }
                        st.members_buf.clear();
                        st.members_buf.extend_from_slice(st.fixed_comb);
                        let fixed_len = st.fixed_comb.len();
                        st.members_buf.extend_from_slice(&st.chosen[..st.pickup]);
                        // 本家と同じく対象枠を単体スコア降順（同スコアはpoolインデックス昇順）に並べる
                        st.members_buf[fixed_len..].sort_by(|&a, &b| {
                            js::cmp_num(st.env.pool[b].score, st.env.pool[a].score).then_with(|| a.cmp(&b))
                        });
                        if let Some(res) = st.env.evaluate_members(st.members_buf, st.local_border)? {
                            let key = TeamKey::from_members(st.members_buf);
                            insert_top_k_dedup(st.local_best, key, res, st.keep_n, st.sort_by_energy);
                            if st.local_best.len() >= st.keep_n {
                                let last_v = rank_of(&st.local_best[st.local_best.len() - 1].1, st.sort_by_energy);
                                if last_v > st.local_border {
                                    st.local_border = last_v;
                                }
                                update_global_border(st.global_border, st.local_border);
                            }
                        }
                        return Ok(());
                    }

                    let g_len = st.plan.groups.len();
                    let max_g = g_len - rem;
                    // 現在のグローバルボーダーを同期
                    let gb = atomic_bits_to_f64(st.global_border.load(Ordering::Relaxed));
                    if gb > st.local_border {
                        st.local_border = gb;
                    }

                    for g in start_g..=max_g {
                        // 1. スコア上界によるサブツリー一括枝刈り（降順なので即 break）
                        if st.use_score_bound {
                            let max_possible = (cur_about + st.fixed_about + st.plan.suffix_top_sum[g][rem]) * st.day_length;
                            if max_possible < st.local_border {
                                break;
                            }
                        }
                        // 2. 差分モード：まだ変更キャラ未選択で、残り全グループに変更キャラがいなければ即 break
                        if st.changed_flags.is_some() && !hit_changed && !st.plan.suffix_changed[g] {
                            break;
                        }
                        // 3. チーム条件による途中枝刈り（sort_by_energy / 初期バフ時でも常に安全）
                        if st.plan.req_healer && !has_healer && !st.plan.suffix_healer[g] {
                            break;
                        }
                        if sleep + st.plan.suffix_sleep[g].min(rem) < st.plan.req_sleep
                            || berry + st.plan.suffix_berry[g].min(rem) < st.plan.req_berry
                            || food + st.plan.suffix_food[g].min(rem) < st.plan.req_food
                            || skill + st.plan.suffix_skill[g].min(rem) < st.plan.req_skill
                        {
                            break;
                        }
                        if (tmask | st.plan.suffix_type_mask[g]) & st.plan.req_type_mask != st.plan.req_type_mask {
                            break;
                        }

                        // 最後の1枠で変更キャラ必須なら、変更フラグのないグループはスキップ
                        if rem == 1 && st.changed_flags.is_some() && !hit_changed && !st.plan.groups[g].has_changed {
                            continue;
                        }

                        let variants = &st.plan.groups[g].variants;
                        for &v in variants {
                            let p = &st.env.pool[v];
                            let v_changed = st
                                .changed_flags
                                .is_some_and(|flags| flags.get(v - st.target_offset).copied().unwrap_or(false));
                            if rem == 1 && st.changed_flags.is_some() && !hit_changed && !v_changed {
                                continue;
                            }
                            let next_about = cur_about + p.score;
                            if st.use_score_bound {
                                let max_possible = (next_about + st.fixed_about + st.plan.suffix_top_sum[g + 1][rem - 1]) * st.day_length;
                                if max_possible < st.local_border {
                                    // グループ内も score 降順なので即 break
                                    break;
                                }
                            }
                            let v_healer = has_healer || is_team_healer(p);
                            let v_sleep = sleep + p.has_sub_skill(SubSkillKind::SleepExpBonus) as usize;
                            let sp = p.base().specialty;
                            let v_berry = berry + (sp == Specialty::Berry) as usize;
                            let v_food = food + (sp == Specialty::Food) as usize;
                            let v_skill = skill + (sp == Specialty::Skill) as usize;
                            let v_tmask = tmask | type_bit(&p.base().type_name);
                            st.chosen[depth] = v;
                            dfs(
                                st,
                                depth + 1,
                                g + 1,
                                next_about,
                                v_healer,
                                v_sleep,
                                v_berry,
                                v_food,
                                v_skill,
                                v_tmask,
                                hit_changed || v_changed,
                            )?;
                        }
                    }
                    Ok(())
                }

                for &g0 in &top_groups {
                    // 先頭グループ g0 を固定して depth=1 から探索
                    let gb = atomic_bits_to_f64(global_border.load(Ordering::Relaxed));
                    if gb > local_border {
                        local_border = gb;
                    }
                    if use_score_bound && (fixed_about + plan.suffix_top_sum[g0][pickup]) * day_length < local_border {
                        let d = done_groups.fetch_add(1, Ordering::Relaxed) + 1;
                        progress(1.0 / 9.0 + (d as f64 / total_groups as f64).min(1.0) * 8.0 / 9.0);
                        continue;
                    }
                    if changed_target_flags.is_some() && !plan.suffix_changed[g0] {
                        let d = done_groups.fetch_add(1, Ordering::Relaxed) + 1;
                        progress(1.0 / 9.0 + (d as f64 / total_groups as f64).min(1.0) * 8.0 / 9.0);
                        continue;
                    }

                    let mut st = DfsState {
                        plan: &plan,
                        env: &mut env,
                        global_border: &global_border,
                        local_best: &mut local_best,
                        local_border,
                        members_buf: &mut members_buf,
                        fixed_comb,
                        fixed_about,
                        pickup,
                        keep_n: search_keep_n,
                        sort_by_energy,
                        use_score_bound,
                        day_length,
                        target_offset,
                        changed_flags: changed_target_flags,
                        eval_tick,
                        chosen: [0; 5],
                    };
                    for &v in &plan.groups[g0].variants {
                        let p = &st.env.pool[v];
                        let v_changed = changed_target_flags
                            .is_some_and(|flags| flags.get(v - target_offset).copied().unwrap_or(false));
                        if pickup == 1 && changed_target_flags.is_some() && !v_changed {
                            continue;
                        }
                        let v_about = p.score;
                        if use_score_bound {
                            let max_possible = (v_about + fixed_about + plan.suffix_top_sum[g0 + 1][pickup - 1]) * day_length;
                            if max_possible < st.local_border {
                                break;
                            }
                        }
                        let v_healer = f_healer || is_team_healer(p);
                        let v_sleep = f_sleep + p.has_sub_skill(SubSkillKind::SleepExpBonus) as usize;
                        let sp = p.base().specialty;
                        let v_berry = f_berry + (sp == Specialty::Berry) as usize;
                        let v_food = f_food + (sp == Specialty::Food) as usize;
                        let v_skill = f_skill + (sp == Specialty::Skill) as usize;
                        let v_tmask = f_type_mask | type_bit(&p.base().type_name);
                        st.chosen[0] = v;
                        dfs(
                            &mut st,
                            1,
                            g0 + 1,
                            v_about,
                            v_healer,
                            v_sleep,
                            v_berry,
                            v_food,
                            v_skill,
                            v_tmask,
                            v_changed,
                        )?;
                    }
                    local_border = st.local_border;
                    eval_tick = st.eval_tick;

                    let d = done_groups.fetch_add(1, Ordering::Relaxed) + 1;
                    progress(1.0 / 9.0 + (d as f64 / total_groups as f64).min(1.0) * 8.0 / 9.0);
                }
            }
            Ok(local_best)
        })
        .collect::<Result<_, _>>()?;

    let mut merged: Vec<(TeamKey, TeamResult)> = Vec::new();
    for (k, r) in seed_results {
        insert_top_k_dedup(&mut merged, k, r, search_keep_n, sort_by_energy);
    }
    for worker_list in per_worker {
        for (k, r) in worker_list {
            insert_top_k_dedup(&mut merged, k, r, search_keep_n, sort_by_energy);
        }
    }
    if should_refine {
        let mut env = TeamEvalEnv::new(config, pool, box_list);
        env.allow_refine_cooking = true;
        let mut refined: Vec<(TeamKey, TeamResult)> = Vec::with_capacity(merged.len());
        for (key, _) in merged {
            let mut members: Vec<usize> = key.ids[..key.len as usize].to_vec();
            members.sort_by(|&a, &b| {
                let fa = a >= target_offset;
                let fb = b >= target_offset;
                fa.cmp(&fb).then_with(|| {
                    if fa {
                        js::cmp_num(env.pool[b].score, env.pool[a].score).then_with(|| a.cmp(&b))
                    } else {
                        a.cmp(&b)
                    }
                })
            });
            if let Some(res) = env.evaluate_members(&members, -1.0)? {
                insert_top_k_dedup(&mut refined, key, res, keep_n, sort_by_energy);
            }
        }
        return Ok(refined.into_iter().map(|(_, r)| r).collect());
    }
    Ok(merged.into_iter().map(|(_, r)| r).collect())
}

/// チームシミュレーション用に正規化された `Config` を作る
pub(crate) fn normalize_team_config(base_config: &Config, request: &TeamSimulationRequest) -> Config {
    let m = master();
    let mut config = base_config.clone();
    config.team_simulation.before_energy = Some(request.before_energy);
    if config.food_unlimited {
        config.food_default_num = m.foods.iter().map(|f| (f.name.clone(), 9999.0)).collect();
    }
    if config.simulation.mode == 2.0 {
        config.simulation.berry_energy_weight = Some(0.0);
        config.simulation.skill_energy_ignore = Some(0.0);
        config.simulation.shard_weight = 0.0;
    }
    if let Some(day) = request.target_day {
        config.team_simulation.day = Some(day);
        config.team_simulation.until_sunday = request.until_sunday;
        if request.until_sunday && request.target_hour > 24.0 {
            let days = request.target_hour / 24.0;
            config.simulation.shard_to_energy = Some(config.research_shard_to_energy((days + 1.0) / 2.0));
            config.team_simulation.day_length = Some(days);
            config.team_simulation.time_length = None;
        } else {
            config.simulation.shard_to_energy = Some(config.research_shard_to_energy(7.0 - day));
            config.team_simulation.day_length = None;
            config.team_simulation.time_length = if request.target_hour != 24.0 { Some(request.target_hour / 24.0) } else { None };
        }
    }
    config.team_simulation.initial_cooking_change = Some(request.initial_cooking_change / 100.0);
    config.team_simulation.initial_cooking_power_up = Some(request.initial_cooking_power_up);
    config
}

/// 候補ポケモン（固定枠・対象枠）を準備する（支配枝刈り込み）
pub(crate) fn prepare_team_candidates(
    config: &Config,
    box_list: &[BoxPokemon],
    evaluate_table: Option<&EvaluateTable>,
) -> Result<Option<(Vec<SimPokemon>, Vec<SimPokemon>, usize)>, String> {
    let m = master();
    let filtered = filter_pokemon(box_list, &config.simulation.filter).pokemon_list;
    // 育成仮定で厳選結果を参照しないなら evaluate_table を渡さず不要な厳選計算を省く
    let need_eval = config.simulation.fix
        && (config.simulation.fix_check_list
            || config.simulation.fix_border.is_some()
            || config.simulation.fix_border_specialty.is_some());
    let first_table = if need_eval { evaluate_table } else { None };
    let mut pokemon_list = simulate_box(config, &filtered, first_table, true)?;
    for r in &mut pokemon_list {
        r.pokemon.sanitize_non_finite();
    }

    let ts = &config.team_simulation;
    let (mut fixed, mut targets, rest) = pick_candidates(&pokemon_list, ts, config.simulation.mode);
    if config.simulation.fix && config.simulation.fix_include_current {
        let mut no_fix_config = config.clone();
        no_fix_config.simulation.fix = false;
        // 育成前側は厳選結果を一切使わないため None を渡して厳選計算をスキップする
        let mut no_fix_list = simulate_box(&no_fix_config, &filtered, None, true)?;
        for r in &mut no_fix_list {
            r.pokemon.sanitize_non_finite();
        }
        let (no_fix_fixed, no_fix_targets, _) = pick_candidates(&no_fix_list, ts, config.simulation.mode);
        for p in no_fix_fixed {
            if !fixed.iter().any(|x| same_variant(x, &p) || is_dominated_by(&p, x)) {
                fixed.push(p);
            }
        }
        for p in no_fix_targets {
            if !targets.iter().any(|x| same_variant(x, &p) || is_dominated_by(&p, x)) {
                targets.push(p);
            }
        }
    }
    let pickup = 5usize.saturating_sub(fixed.iter().map(|x| x.box_index()).collect::<HashSet<_>>().len());

    // ヒーラー指定があるのに対象ポケモン(固定枠+候補枠)にいなければ追加
    if ts.require.healer && !fixed.iter().any(is_team_healer) && !targets.iter().any(is_team_healer) {
        match rest.iter().filter(|x| is_team_healer(x)).max_by(|a, b| js::cmp_num(a.score, b.score)) {
            Some(top) => targets.push(top.clone()),
            None => return Ok(None),
        }
    }

    // タイプ指定があるのに対象ポケモンがいなければ追加
    for berry in &m.berries {
        if ts.require.type_num.get(&berry.type_name).is_some_and(|n| *n != 0.0 && !n.is_nan())
            && !targets.iter().any(|x| x.base().type_name == berry.type_name)
        {
            match rest.iter().find(|x| x.base().type_name == berry.type_name) {
                Some(top) => targets.push(top.clone()),
                None => return Ok(None),
            }
        }
    }

    targets.sort_by(|a, b| js::cmp_num(b.score, a.score));
    Ok(Some((fixed, targets, pickup)))
}

/// 本家 simulation.vue の `simulation()`
pub fn run_team_simulation(
    base_config: &Config,
    box_list: &[BoxPokemon],
    evaluate_table: Option<&EvaluateTable>,
    request: &TeamSimulationRequest,
    progress: &(dyn Fn(f64) + Sync),
) -> Result<TeamSimulationResult, String> {
    let config = normalize_team_config(base_config, request);
    progress(0.0);
    let Some((fixed, targets, pickup)) = prepare_team_candidates(&config, box_list, evaluate_table)? else {
        progress(1.0);
        return Ok(TeamSimulationResult { target_day: config.team_simulation.day, team_list: Vec::new() });
    };
    progress(1.0 / 9.0);

    let result_num = config.team_simulation.result_num.max(0.0) as usize;
    let keep_n = result_num.max(10);
    let mut team_list = search_teams_bnb(
        &config,
        &fixed,
        &targets,
        box_list,
        pickup,
        keep_n,
        None,
        &[],
        -1.0,
        progress,
    )?;
    team_list.truncate(result_num);
    progress(1.0);
    Ok(TeamSimulationResult { target_day: config.team_simulation.day, team_list })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate_table::{EvalLv, Progress};

    struct NoopProgress;
    impl Progress for NoopProgress {
        fn set(&self, _: f64, _: &str) {}
    }

    #[test]
    fn tmp_compare_same_species_matches_individual_evaluate() {
        let mut config = Config::default_config();
        config.kaihou_evaluate = true;
        let a = BoxPokemon {
            name: "ピカチュウ".into(),
            lv: 10.0,
            skill_lv: Some(1.0),
            food_list: vec!["とくせんリンゴ".into(), "とくせんリンゴ".into(), "とくせんリンゴ".into()],
            sub_skill_list: vec!["きのみの数S".into(), "おてつだいスピードM".into(), String::new(), String::new(), String::new()],
            nature: "いじっぱり".into(),
            ..Default::default()
        };
        let b = BoxPokemon {
            name: "ピカチュウ".into(),
            lv: 10.0,
            skill_lv: Some(1.0),
            food_list: vec!["とくせんリンゴ".into(), "あったかジンジャー".into(), "とくせんリンゴ".into()],
            sub_skill_list: vec!["おてつだいボーナス".into(), "おてつだいスピードS".into(), String::new(), String::new(), String::new()],
            nature: "さみしがり".into(),
            ..Default::default()
        };
        let single_a = simulate_tmp_evaluate(&config, &a, false, &NoopProgress).unwrap();
        let single_b = simulate_tmp_evaluate(&config, &b, true, &NoopProgress).unwrap();
        let (cmp_a, cmp_b) = simulate_tmp_compare(&config, &a, false, &b, true, &NoopProgress).unwrap();

        let er_sa = single_a.evaluate_result.as_ref().unwrap();
        let er_ca = cmp_a.evaluate_result.as_ref().unwrap();
        assert_eq!(er_sa.get(EvalLv::Lv(50), "ライチュウ").unwrap().get("energy").unwrap().rate, er_ca.get(EvalLv::Lv(50), "ライチュウ").unwrap().get("energy").unwrap().rate);

        let er_sb = single_b.evaluate_result.as_ref().unwrap();
        let er_cb = cmp_b.evaluate_result.as_ref().unwrap();
        let m_sb = er_sb.get(EvalLv::Lv(50), "ライチュウ").unwrap().get("energy").unwrap().pure_mint.as_ref().unwrap().rate;
        let m_cb = er_cb.get(EvalLv::Lv(50), "ライチュウ").unwrap().get("energy").unwrap().pure_mint.as_ref().unwrap().rate;
        assert_eq!(m_sb, m_cb);
    }

    #[test]
    fn initial_sunday_buffs_apply_to_monday_first_meal() {
        let mut config = Config::default_config();
        config.simulation.pot_size = 87.0;
        config.simulation.camp_ticket = true;
        config.simulation.cooking_type = Some("カレー".into());
        config.food_unlimited = true;

        // 料理パワーアップも料理チャンスも持たない5匹固定でテスト
        let box_list: Vec<BoxPokemon> = (0..5)
            .map(|i| BoxPokemon {
                index: i,
                name: "ピカチュウ".into(),
                lv: 30.0,
                skill_lv: Some(1.0),
                food_list: vec!["とくせんリンゴ".into(), "とくせんリンゴ".into(), "とくせんリンゴ".into()],
                sub_skill_list: vec![String::new(); 5],
                nature: "まじめ".into(),
                fix: Some(1.0),
                ..Default::default()
            })
            .collect();
        let req = TeamSimulationRequest {
            target_day: None,
            until_sunday: false,
            target_hour: 24.0,
            initial_cooking_change: 70.0,
            initial_cooking_power_up: 200.0,
            before_energy: 0.0,
        };
        let res = run_team_simulation(&config, &box_list, None, &req, &|_| {}).unwrap();
        let team = &res.team_list[0];
        // 月曜1食目: round(87 * 1.5) + 200 = 131 + 200 = 331 (キャンチケ1.5倍は初期拡張にかからない)
        assert!((team.cooking_list[0].pot_size - 331.0).abs() < 1e-9);
        // 月曜2食目: 131
        assert!((team.cooking_list[1].pot_size - 131.0).abs() < 1e-9);
        // 月曜1食目の大成功倍率: 1.0 + (0.1 + 0.7) = 1.8 (料理チャンス持ちがいなくても効く)
        assert!((team.cooking_list[0].success_power - 1.8).abs() < 1e-9);
    }

    #[test]
    fn until_sunday_simulates_remaining_days_and_sunday_bonus() {
        let mut config = Config::default_config();
        config.simulation.pot_size = 69.0;
        config.simulation.camp_ticket = false;
        config.simulation.cooking_type = Some("カレー".into());
        config.team_simulation.cooking_num = 9.0;
        config.food_unlimited = true;

        let box_list: Vec<BoxPokemon> = (0..5)
            .map(|i| BoxPokemon {
                index: i,
                name: "ピカチュウ".into(),
                lv: 30.0,
                skill_lv: Some(1.0),
                food_list: vec!["とくせんリンゴ".into(), "とくせんリンゴ".into(), "とくせんリンゴ".into()],
                sub_skill_list: vec![String::new(); 5],
                nature: "まじめ".into(),
                fix: Some(1.0),
                ..Default::default()
            })
            .collect();

        // 金曜(4)〜日曜(6) = 3日(72時間・9食分)
        let req = TeamSimulationRequest {
            target_day: Some(4.0),
            until_sunday: true,
            target_hour: 72.0,
            initial_cooking_change: 0.0,
            initial_cooking_power_up: 0.0,
            before_energy: 0.0,
        };
        let res = run_team_simulation(&config, &box_list, None, &req, &|_| {}).unwrap();
        let team = &res.team_list[0];
        assert_eq!(team.cooking_list.len(), 9);
        // 平日6食(金3・土3)は鍋69・大成功倍率1.1、日曜3食は鍋138・大成功倍率1.6
        for i in 0..6 {
            assert!((team.cooking_list[i].pot_size - 69.0).abs() < 1e-9);
            assert!((team.cooking_list[i].success_power - 1.1).abs() < 1e-9);
        }
        for i in 6..9 {
            assert!((team.cooking_list[i].pot_size - 138.0).abs() < 1e-9);
            assert!((team.cooking_list[i].success_power - 1.6).abs() < 1e-9);
        }

        // 金曜昼スタート(8食分)なら平日5食＋日曜3食になる
        config.team_simulation.cooking_num = 8.0;
        let req_noon = TeamSimulationRequest { target_hour: 60.0, ..req };
        let res_noon = run_team_simulation(&config, &box_list, None, &req_noon, &|_| {}).unwrap();
        let team_noon = &res_noon.team_list[0];
        assert_eq!(team_noon.cooking_list.len(), 8);
        assert!((team_noon.cooking_list[4].pot_size - 69.0).abs() < 1e-9);
        assert!((team_noon.cooking_list[5].pot_size - 138.0).abs() < 1e-9);
    }

    #[test]
    fn fix_include_current_keeps_unassumed_top_candidates() {
        let mut config = Config::default_config();
        config.simulation.bag_over_operation = false;
        config.simulation.fix = true;
        config.simulation.fix_lv = Some(60.0);
        config.simulation.fix_evolve = true;
        config.simulation.fix_border = Some(0.0);
        config.team_simulation.max_rank_berry = 5.0;
        config.team_simulation.max_rank_food = 0.0;
        config.team_simulation.max_rank_all = 0.0;
        config.team_simulation.max_rank_not_support = 0.0;

        // 既に育っているピカチュウ(index=0)と、Lv10で育成仮定後に強くなるピチュー5匹(index=1..6)
        let mut box_list = vec![BoxPokemon {
            index: 0,
            name: "ピカチュウ".into(),
            lv: 50.0,
            skill_lv: Some(1.0),
            food_list: vec!["とくせんリンゴ".into(), "とくせんリンゴ".into(), "とくせんリンゴ".into()],
            sub_skill_list: vec![String::new(); 5],
            nature: "まじめ".into(),
            ..Default::default()
        }];
        for i in 1..=5 {
            box_list.push(BoxPokemon {
                index: i,
                name: "ピチュー".into(),
                lv: 10.0,
                skill_lv: Some(1.0),
                food_list: vec!["とくせんリンゴ".into(), "とくせんリンゴ".into(), "とくせんリンゴ".into()],
                sub_skill_list: vec![
                    "きのみの数S".into(),
                    "おてつだいスピードM".into(),
                    "おてつだいスピードS".into(),
                    String::new(),
                    String::new(),
                ],
                nature: "いじっぱり".into(),
                ..Default::default()
            });
        }

        let req = TeamSimulationRequest {
            target_day: Some(0.0),
            until_sunday: false,
            target_hour: 24.0,
            initial_cooking_change: 0.0,
            initial_cooking_power_up: 0.0,
            before_energy: 0.0,
        };

        use crate::evaluate_table::{EvaluateTable, PercentileSet};
        let mut table = EvaluateTable::default();
        let mut by_lv = BTreeMap::new();
        for lv in config.select_evaluate.enabled_levels() {
            let mut by_food = HashMap::new();
            by_food.insert("000".to_string(), PercentileSet::default());
            by_lv.insert(lv, by_food);
        }
        table.pokemon.insert("ライチュウ".to_string(), by_lv);

        // 育成仮定なしではピカチュウ(index=0)が1位にいる
        let mut no_fix_cfg = config.clone();
        no_fix_cfg.simulation.fix = false;
        let no_fix_res = run_team_simulation(&no_fix_cfg, &box_list, Some(&table), &req, &|_| {}).unwrap();
        let has_pika = |res: &TeamSimulationResult| {
            res.team_list.iter().any(|t| {
                t.pokemon_list.iter().any(|m| match m {
                    TeamMember::Pokemon { pokemon, .. } => pokemon.box_index() == Some(0) && pokemon.lv == 50.0,
                    _ => false,
                })
            })
        };
        assert!(has_pika(&no_fix_res));

        // 育成仮定ON + fix_include_current=false では上位5枠から押し出され、かつLv60ライチュウに上書きされる
        config.simulation.fix_include_current = false;
        let off_res = run_team_simulation(&config, &box_list, Some(&table), &req, &|_| {}).unwrap();
        assert!(!has_pika(&off_res));

        // fix_include_current=true なら育成前のピカチュウ(index=0, lv=50)も候補に残る
        config.simulation.fix_include_current = true;
        let on_res = run_team_simulation(&config, &box_list, Some(&table), &req, &|_| {}).unwrap();
        assert!(has_pika(&on_res));
    }

    fn simple_box(index: usize, name: &str, lv: f64, food: &str) -> BoxPokemon {
        BoxPokemon {
            index,
            name: name.into(),
            lv,
            skill_lv: Some(1.0),
            food_list: vec![food.into(), food.into(), food.into()],
            sub_skill_list: vec![String::new(); 5],
            nature: "まじめ".into(),
            ..Default::default()
        }
    }

    #[test]
    fn require_healer_includes_at_least_one_eligible_healer() {
        let mut config = Config::default_config();
        config.simulation.bag_over_operation = false;
        config.simulation.fix = false;
        config.team_simulation.max_rank_berry = 10.0;
        config.team_simulation.max_rank_food = 0.0;
        config.team_simulation.max_rank_all = 0.0;
        config.team_simulation.max_rank_not_support = 0.0;
        config.team_simulation.require.healer = true;

        let req = TeamSimulationRequest {
            target_day: Some(0.0),
            until_sunday: false,
            target_hour: 24.0,
            initial_cooking_change: 0.0,
            initial_cooking_power_up: 0.0,
            before_energy: 0.0,
        };

        // 対象外ヒーラーのみ(ハピナス・ツボツボ・クレセリア・ヤドキング・カイリュー)では編成が成立しない
        let non_healers = vec![
            simple_box(0, "ハピナス", 50.0, "とくせんエッグ"),
            simple_box(1, "ツボツボ", 50.0, "ピュアなオイル"),
            simple_box(2, "クレセリア", 50.0, "あったかジンジャー"),
            simple_box(3, "ヤドキング", 50.0, "リラックスカカオ"),
            simple_box(4, "カイリュー", 50.0, "げきからハーブ"),
        ];
        let res_empty = run_team_simulation(&config, &non_healers, None, &req, &|_| {}).unwrap();
        assert!(res_empty.team_list.is_empty());

        // 対象ヒーラー(サーナイト・パーモット)が2体含まれる場合も1匹に限定せず両方含むチームも許容される
        let with_healers = vec![
            simple_box(0, "サーナイト", 50.0, "とくせんリンゴ"),
            simple_box(1, "パーモット", 50.0, "リラックスカカオ"),
            simple_box(2, "ライチュウ", 50.0, "とくせんリンゴ"),
            simple_box(3, "バクフーン", 50.0, "あったかジンジャー"),
            simple_box(4, "オーダイル", 50.0, "マメミート"),
        ];
        let res_ok = run_team_simulation(&config, &with_healers, None, &req, &|_| {}).unwrap();
        assert_eq!(res_ok.team_list.len(), 1);
        let healer_count = res_ok.team_list[0]
            .pokemon_list
            .iter()
            .filter(|m| matches!(m, TeamMember::Pokemon { pokemon, .. } if is_team_healer(pokemon)))
            .count();
        assert_eq!(healer_count, 2);
    }

    #[test]
    fn sort_by_energy_picks_highest_energy_team_from_all_candidates() {
        let mut config = Config::default_config();
        config.simulation.bag_over_operation = false;
        config.simulation.fix = false;
        config.simulation.shard_weight = 200.0;
        config.team_simulation.max_rank_berry = 10.0;
        config.team_simulation.max_rank_food = 0.0;
        config.team_simulation.max_rank_all = 0.0;
        config.team_simulation.max_rank_not_support = 0.0;
        config.team_simulation.result_num = 1.0;

        let req = TeamSimulationRequest {
            target_day: Some(0.0),
            until_sunday: false,
            target_hour: 24.0,
            initial_cooking_change: 0.0,
            initial_cooking_power_up: 0.0,
            before_energy: 0.0,
        };

        // ルカリオ(ゆめのかけらゲットS)はスコアが高く、バクフーンは最終エナジーが高い
        let mut lucario = simple_box(0, "ルカリオ", 50.0, "ピュアなオイル");
        lucario.skill_lv = Some(7.0);
        let box_list = vec![
            lucario,
            simple_box(1, "バクフーン", 50.0, "あったかジンジャー"),
            simple_box(2, "ライチュウ", 50.0, "とくせんリンゴ"),
            simple_box(3, "オーダイル", 50.0, "マメミート"),
            simple_box(4, "メガニウム", 50.0, "リラックスカカオ"),
            simple_box(5, "トドゼルガ", 50.0, "ピュアなオイル"),
        ];

        config.team_simulation.sort_by_energy = false;
        let by_score = run_team_simulation(&config, &box_list, None, &req, &|_| {}).unwrap();
        assert_eq!(by_score.team_list.len(), 1);

        config.team_simulation.sort_by_energy = true;
        let by_energy = run_team_simulation(&config, &box_list, None, &req, &|_| {}).unwrap();
        assert_eq!(by_energy.team_list.len(), 1);

        assert!(by_score.team_list[0].score > by_energy.team_list[0].score);
        assert!(by_energy.team_list[0].energy > by_score.team_list[0].energy);
    }

    #[test]
    fn help_cover_and_cheek_rub_reactivate_chain_in_team() {
        let m = master();
        let cover = m.skill("おてつだいカバーS").expect("おてつだいカバーS");
        assert_eq!(cover.kind, SkillKind::HelpCoverS);
        assert_eq!(cover.reactivate_trials.as_deref(), Some(&[1.0, 2.0, 2.0, 3.0, 4.0, 5.0, 6.0][..]));
        assert!(cover.evaluate_energy.is_some());

        let mut config = Config::default_config();
        config.simulation.bag_over_operation = false;
        config.simulation.fix = false;
        config.team_simulation.max_rank_berry = 10.0;
        config.team_simulation.max_rank_food = 0.0;
        config.team_simulation.max_rank_all = 0.0;
        config.team_simulation.max_rank_not_support = 0.0;
        config.team_simulation.result_num = 1.0;

        let req = TeamSimulationRequest {
            target_day: Some(0.0),
            until_sunday: false,
            target_hour: 24.0,
            initial_cooking_change: 0.0,
            initial_cooking_power_up: 0.0,
            before_energy: 0.0,
        };

        let mut arcanine = simple_box(0, "ウインディ(ヒスイのすがた)", 50.0, "げきからハーブ");
        arcanine.skill_lv = Some(7.0);
        let mut togedemaru = simple_box(1, "トゲデマル", 50.0, "モーモーミルク");
        togedemaru.skill_lv = Some(6.0);
        let box_list = vec![
            arcanine,
            togedemaru,
            simple_box(2, "ライチュウ", 50.0, "とくせんリンゴ"),
            simple_box(3, "バクフーン", 50.0, "あったかジンジャー"),
            simple_box(4, "メガニウム", 50.0, "リラックスカカオ"),
        ];

        let res = run_team_simulation(&config, &box_list, None, &req, &|_| {}).unwrap();
        assert_eq!(res.team_list.len(), 1);
        // ウインディ(ヒスイのすがた)とトゲデマルの相互追加発動により、ライチュウのスキル発動回数が増加している
        let raichu = res.team_list[0]
            .pokemon_list
            .iter()
            .find_map(|m| match m {
                TeamMember::Pokemon { pokemon, .. } if pokemon.base().name == "ライチュウ" => Some(pokemon),
                _ => None,
            })
            .expect("ライチュウ");
        assert!(raichu.skill_per_day > 0.0);
    }
}
