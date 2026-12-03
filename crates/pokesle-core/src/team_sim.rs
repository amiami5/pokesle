//! チームシミュレーション(本家 `models/simulation/team-simulator.ts` と `pages/simulation.vue` の計算部分)

use std::collections::{BTreeMap, HashMap, HashSet};

use rayon::prelude::*;

use crate::box_sim::{BoxResult, BoxSimulator};
use crate::config::Config;
use crate::cooking::{self, ChanceWeekEffect, EvaluatedCooking};
use crate::data::{berry_energy_at, master, SkillKind, Specialty, SubSkillKind};
use crate::evaluate_table::EvaluateTable;
use crate::filter::filter_pokemon;
use crate::help_rate::HelpRate;
use crate::js;
use crate::sim_pokemon::{BoxPokemon, SimPokemon};
use crate::simulator::{HelpOption, Mode, PokemonSimulator, TeamCtx};

/// ナイトキャップピカチュウ(本家 `data/nightcap_pikachu.js`)
#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
pub struct CookingResult {
    /// マスターの料理インデックス
    pub cooking: usize,
    pub fix_energy: f64,
    pub energy: f64,
    pub success_power: f64,
    pub add_energy: f64,
    pub pot_size: f64,
}

#[derive(Debug, Clone)]
pub struct TeamResult {
    pub before_energy: Option<f64>,
    pub energy: f64,
    pub raw_energy: f64,
    pub energy_shard: f64,
    pub research_exp: f64,
    pub bonus_shard: f64,
    pub skill_shard: f64,
    pub today_shard: f64,
    pub today_research_exp: f64,
    pub score: f64,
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

/// 本家 team-simulator の 'simulate'(Worker 1つ分)
pub fn simulate_team(input: &TeamInput, progress: &(dyn Fn(usize) + Sync)) -> Result<Vec<TeamResult>, String> {
    let m = master();
    let config = input.config;
    let sim = &config.simulation;
    let ts = &config.team_simulation;
    let sort_by_energy = ts.sort_by_energy;
    let food_len = m.foods.len();
    let mut best_result: Vec<TeamResult> = Vec::new();
    let mut border_score = -1.0_f64;

    // プール: 固定 + 対象
    let mut pool: Vec<SimPokemon> = input.fixed_pokemon_list.iter().chain(input.target_pokemon_list).cloned().collect();
    let target_offset = input.fixed_pokemon_list.len();

    // 固定ポケモンをボックス番号ごとにまとめる(同じ個体の別候補)
    let mut box_no_map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, p) in input.fixed_pokemon_list.iter().enumerate() {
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

    let mut cooking_chance_cache: HashMap<u64, ChanceWeekEffect> = HashMap::new();

    // 料理を良い順にソート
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
                // 本家では未知のカテゴリ名は undefined になり、料理なしとして扱われる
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

    let mut simulator = PokemonSimulator::new(config.clone(), Mode::Team);
    let mut help_rate = HelpRate::new(config, None);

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
    let target_scores: Vec<f64> = input.target_pokemon_list.iter().map(|p| p.score).collect();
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

    // ホットループ内で使い回す作業用バッファ
    let mut add_food_num = vec![0.0; food_len];
    let mut food_num = vec![0.0; food_len];
    let mut use_food_num = vec![0.0; food_len];
    let mut cooking_results: Vec<CookingResult> = Vec::with_capacity(21);
    let mut selected: Vec<Option<(&EvaluatedCooking, f64, f64, bool, usize)>> = Vec::with_capacity(21);
    let mut remain: Vec<(usize, f64, f64)> = Vec::with_capacity(food_len);
    let mut count = 0usize;

    for fixed in &fixed_combination_list {
        let fixed_about: f64 = fixed.iter().fold(0.0, |a, &i| a + pool[i].score);
        let mut members: Vec<usize> = Vec::with_capacity(5);

        let mut body = |combination: &[usize], about_score: f64, pool: &mut Vec<SimPokemon>| -> Result<(), String> {
            // 初期バフ(1食目の鍋拡張・料理チャンス)があると単体概算スコア合計より実スコアが大きく跳ねるため、
            // 枝刈りで料理シナジーの高いチームを取りこぼさないよう無効化する。
            // 最終エナジー順のときも単体スコア合計がエナジーの上界にならないため無効化する。
            if !sort_by_energy && !has_initial_buff && (about_score + fixed_about) * day_length < border_score {
                return Ok(());
            }
            members.clear();
            members.extend_from_slice(fixed);
            members.extend(combination.iter().map(|&i| i + target_offset));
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
                let p = &pool[i];
                let base = p.base();
                // 通常といつ育モードは同じPTに入らない
                let bidx = p.box_index();
                if no_dup[..no_dup_len].contains(&bidx) {
                    return Ok(());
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
                    if used > pool_candy_limit[i] {
                        return Ok(());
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

            if suimin_count < req.suimin_exp || sp_berry < req_berry || sp_food < req_food || sp_skill < req_skill {
                return Ok(());
            }
            if req.healer && !members.iter().any(|&i| is_team_healer(&pool[i])) {
                return Ok(());
            }
            for (t, n) in &required_type_num {
                let cnt = members.iter().filter(|&&i| pool[i].base().type_name == *t).count() as f64;
                if cnt < *n {
                    return Ok(());
                }
            }
            // 伝説は2匹以上入れられない(ラティアスとラティオスの組み合わせは可)
            if legend_num >= 2 {
                let has = |n: &str| members.iter().any(|&i| pool[i].base().name == n);
                if !(legend_num == 2 && has("ラティアス") && has("ラティオス")) {
                    return Ok(());
                }
            }
            if sim.fix
                && sim.fix_resource_mode != 0.0
                && let Some(shard) = config.candy.shard.filter(|x| *x != 0.0)
                && use_total_shard > shard
            {
                return Ok(());
            }
            // 同タイプで異なるポケモン名の数(おてつだいブースト用)
            let mut help_boost_counts = [0.0_f64; 5];
            for (k, &i) in members.iter().enumerate() {
                let ty = pool[i].base().type_name.as_str();
                let mut names: [&str; 5] = [""; 5];
                let mut nlen = 0usize;
                for &j in &members {
                    let b = pool[j].base();
                    if b.type_name == ty && !names[..nlen].contains(&b.name.as_str()) {
                        names[nlen] = b.name.as_str();
                        nlen += 1;
                    }
                }
                help_boost_counts[k] = nlen as f64;
            }

            // 個々の評価
            for &i in members.iter() {
                let mut p = std::mem::take(&mut pool[i]);
                let ctx = TeamCtx { pool: pool.as_slice(), members: &members, self_idx: i };
                simulator.calc_status(&mut p, help_bonus_count, genki_bonus_count, Some(&ctx));
                pool[i] = p;
            }
            help_rate.calc_team_heal(pool, &members, None);

            // ほっぺすりすりによる追加発動
            let mut base_spd = [0.0_f64; 5];
            let mut togedemaru = [0usize; 5];
            let mut togedemaru_len = 0usize;
            for (k, &i) in members.iter().enumerate() {
                base_spd[k] = simulator.calc_skill_per_day(&pool[i]);
                if pool[i].skill().kind == SkillKind::Hoppesurisuri {
                    togedemaru[togedemaru_len] = k;
                    togedemaru_len += 1;
                }
            }
            let mut total_spd = base_spd;
            if togedemaru_len > 0 {
                for _ in 0..10 {
                    let mut next = base_spd;
                    for &e in &togedemaru[..togedemaru_len] {
                        let executor_spd = total_spd[e];
                        let select_rate = 1.0 / (mlen as f64 - 1.0);
                        let power = pool[members[e]].fixed_skill_lv + 1.0;
                        for t in 0..mlen {
                            if e == t {
                                continue;
                            }
                            let reactivate = 1.0 - (1.0 - pool[members[t]].skill_rate).powf(power);
                            next[t] += executor_spd * select_rate * reactivate;
                        }
                    }
                    let diff = js::max_of((0..mlen).map(|k| (next[k] - total_spd[k]).abs()));
                    total_spd = next;
                    if diff < 1e-6 {
                        break;
                    }
                }
            }

            let mut energy = 0.0;
            let mut skill_shard = 0.0;
            add_food_num.fill(0.0);
            let mut cooking_power_up_effect_list = [0.0_f64; 21];
            let mut total_cooking_chance_effect = 0.0;
            for (k, &i) in members.iter().enumerate() {
                let mut p = std::mem::take(&mut pool[i]);
                let ctx = TeamCtx { pool: pool.as_slice(), members: &members, self_idx: i };
                let opt = HelpOption {
                    team: Some(ctx),
                    box_pokemon_list: input.box_pokemon_list,
                    help_boost_count: Some(help_boost_counts[k]),
                    additional_skill_per_day: total_spd[k] - base_spd[k],
                    ..Default::default()
                };
                let r = simulator.calc_help(&mut p, &opt);
                pool[i] = p;
                r?;
                let p = &mut pool[i];

                if p.day_help_rate * 100.0 < ts.require.day_help_rate || p.night_help_rate * 100.0 < ts.require.night_help_rate {
                    return Ok(());
                }
                energy += p.b_ep_d;
                energy += p.skill_energy_per_day;
                skill_shard += p.shard;
                for f in 0..food_len {
                    add_food_num[f] += p.food_count[f];
                }
                p.shard *= day_length;
                p.skill_per_day *= day_length;

                // 料理パワーアップを発動回数に応じて振り分ける
                let skill_num = (p.skill_per_day / if p.skill().kind == SkillKind::Metronome { metronome_len } else { 1.0 }).floor();
                let mut j = 0.0;
                while j < skill_num {
                    let slot = if ts.until_sunday && !cooking_timing_list.is_empty() {
                        (j / skill_num * cooking_timing_list.len() as f64).floor() as usize
                    } else {
                        (j / skill_num * 3.0 * day_length).floor() as usize
                    };
                    if let Some(s) = cooking_power_up_effect_list.get_mut(slot) {
                        *s += p.cooking_power_up_effect;
                    }
                    j += 1.0;
                }
                total_cooking_chance_effect += p.cooking_chance_effect;
            }
            if let Some(nc) = &night_cap {
                for f in 0..food_len {
                    add_food_num[f] += nc.food_count[f];
                }
            }

            if day_length != 1.0 {
                energy *= day_length;
                skill_shard *= day_length;
                total_cooking_chance_effect *= day_length;
                for x in &mut add_food_num {
                    *x *= day_length;
                }
            }
            for f in 0..food_len {
                food_num[f] = default_food_num[f] + add_food_num[f];
            }
            use_food_num.fill(0.0);

            // 料理
            cooking_results.clear();
            let mut remain_food_energy = 0.0;
            if sim.cooking_weight > 0.0 {
                selected.clear();
                for (count, &(week, i)) in cooking_timing_list.iter().enumerate() {
                    let base_pot = if week == 6.0 { sim.pot_size * 2.0 } else { sim.pot_size };
                    let mut pot_size = sim.event_bonus.pot.apply(
                        base_pot,
                        cooking_power_up_effect_list.get(count).copied().unwrap_or(f64::NAN),
                        sim.camp_ticket,
                    );
                    if count == 0 && initial_pot_up != 0.0 {
                        // 日曜仕込み等の初期鍋拡張は、いいキャンプチケット(1.5倍)の対象外として加算する
                        pot_size += initial_pot_up;
                    }
                    let mut best = None;
                    for c in &target_cooking_list {
                        let cooking = c.cooking();
                        if cooking.food_num <= pot_size && cooking.food_list.iter().all(|cf| food_num[cf.food] >= cf.num) {
                            for cf in &cooking.food_list {
                                food_num[cf.food] -= cf.num;
                                use_food_num[cf.food] += cf.num;
                            }
                            best = Some((c, week, pot_size, week == 6.0, (week * 3.0) as usize + i));
                            break;
                        }
                    }
                    selected.push(best);
                }

                let key = js::num_key(total_cooking_chance_effect);
                let chance = cooking_chance_cache.entry(key).or_insert_with(|| {
                    if ts.until_sunday {
                        cooking::get_chance_effect_for_meals(total_cooking_chance_effect, &is_sunday_list, initial_change)
                    } else {
                        cooking::get_chance_week_effect(total_cooking_chance_effect, ts.day, initial_change)
                    }
                });

                // 余った食材(エナジーの高い順: 事前ソート済みの順で詰めるだけ)
                remain.clear();
                for &(f, e) in &foods_by_energy {
                    remain.push((f, food_num[f], e));
                }
                let mut remain_pos = 0usize;
                for (meal_idx, s) in selected.iter().enumerate() {
                    let Some((c, _week, pot_size, sunday, index)) = *s else {
                        return Err("料理が見つかりません".into());
                    };
                    let cooking = c.cooking();
                    let mut pot_remain = pot_size - cooking.food_num;
                    let prob_idx = if ts.until_sunday {
                        meal_idx
                    } else if ts.day.is_none() {
                        index
                    } else {
                        index % 3
                    };
                    if multi_day {
                        let mut add_food_power = 0.0;
                        if sim.remain_food_mode == 0.0 {
                            while pot_remain > 0.0 && remain_pos < remain.len() {
                                let r = &mut remain[remain_pos];
                                let num = js::min(pot_remain, r.1);
                                pot_remain -= num;
                                r.1 -= num;
                                add_food_power += r.2 * if Some(r.0) == event_food_idx { 1.5 } else { 1.0 } * num;
                                if r.1 <= 0.0 {
                                    remain_pos += 1;
                                }
                            }
                        }
                        let sp = chance.success_probability_list.get(prob_idx).copied().unwrap_or(f64::NAN) * if sunday { 2.0 } else { 1.0 } + 1.0;
                        let e = (c.fix_energy + add_food_power) * sp * sim.cooking_weight;
                        cooking_results.push(CookingResult { cooking: c.index, fix_energy: c.fix_energy, energy: e, success_power: sp, add_energy: add_food_power, pot_size });
                        energy += e;
                    } else {
                        let sp = chance.success_probability_list.get(prob_idx).copied().unwrap_or(f64::NAN) * if sunday { 2.0 } else { 1.0 } + 1.0;
                        let e = c.fix_energy * sp * sim.cooking_weight;
                        cooking_results.push(CookingResult { cooking: c.index, fix_energy: c.fix_energy, energy: e, success_power: sp, add_energy: 0.0, pot_size });
                        energy += e;
                    }
                }
                if sim.remain_food_mode == 1.0 {
                    remain_food_energy = remain[remain_pos..]
                        .iter()
                        .fold(0.0, |s, &(f, _, _)| s + food_energy_map[f].unwrap_or(0.0) * add_food_num[f] * sim.remain_food_rate);
                    energy += remain_food_energy;
                }
            }

            // フィールドボーナス
            let raw_energy = energy;
            energy *= (100.0 + sim.field_bonus()) / 100.0;
            if energy.is_nan() {
                return Err("計算ロジックに誤りが見つかりました".into());
            }

            let research_shard_rate = sim.event_bonus.research.shard;
            let research_shard_per_energy = config.research_shard_rate();
            let rrm = sim.research_rank_max;
            let (base_energy_shard, energy_shard, research_exp, today_shard, today_research_exp);
            if let Some(day) = ts.day {
                if multi_day {
                    let avg_days = (day_length + 1.0) / 2.0;
                    base_energy_shard = energy * avg_days * research_shard_per_energy;
                    energy_shard = base_energy_shard * research_shard_rate;
                    research_exp = if rrm { base_energy_shard * 0.5 } else { 0.0 };
                    let before = ts.before_energy.unwrap_or(0.0);
                    let base_today_shard = (before * day_length.ceil() + energy * avg_days) * research_shard_per_energy;
                    today_shard = base_today_shard * research_shard_rate;
                    today_research_exp = if rrm { base_today_shard * 0.5 } else { 0.0 };
                } else {
                    let shard_energy = energy * (7.0 - day);
                    base_energy_shard = shard_energy * research_shard_per_energy;
                    energy_shard = base_energy_shard * research_shard_rate;
                    research_exp = if rrm { base_energy_shard * 0.5 } else { 0.0 };
                    let before = ts.before_energy.unwrap_or(0.0);
                    let base_today_shard = (before + energy) * research_shard_per_energy;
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
            let bonus_shard = today_shard * shard_bonus_count * 0.06 + today_research_exp * research_count * 0.09;
            let event_shard = energy_shard - base_energy_shard;
            let shard_rate = if base_energy_shard + research_exp > 0.0 {
                (event_shard + bonus_shard + skill_shard) / (base_energy_shard + research_exp)
            } else {
                0.0
            };
            let score = energy * (shard_rate * sim.shard_weight / 100.0 + 1.0);

            let rank_value = if sort_by_energy { energy } else { score };
            if border_score < rank_value {
                let mut list: Vec<TeamMember> = members
                    .iter()
                    .map(|&i| {
                        let mut p = pool[i].clone();
                        p.self_heal_list.clear();
                        p.other_heal_list.clear();
                        p.sanitize_non_finite();
                        if day_length != 1.0 {
                            for x in &mut p.food_count {
                                *x *= day_length;
                            }
                        }
                        let shard_bonus = p.shard
                            + if p.has_sub_skill(SubSkillKind::ShardBonus) { today_shard * 0.06 } else { 0.0 }
                            + if p.has_sub_skill(SubSkillKind::ResearchExpBonus) { today_research_exp * 0.09 } else { 0.0 };
                        TeamMember::Pokemon { pokemon: Box::new(p), shard_bonus }
                    })
                    .collect();
                if let Some(nc) = &night_cap {
                    let mut nc = nc.clone();
                    if day_length != 1.0 {
                        for x in &mut nc.food_count {
                            *x *= day_length;
                        }
                    }
                    list.push(TeamMember::NightCapPikachu(nc));
                }
                best_result.push(TeamResult {
                    before_energy: ts.before_energy,
                    energy,
                    raw_energy,
                    energy_shard,
                    research_exp,
                    bonus_shard,
                    skill_shard,
                    today_shard,
                    today_research_exp,
                    score,
                    shard_bonus_count,
                    research_exp_bonus_count: research_count,
                    pokemon_list: list,
                    use_food_num: use_food_num.clone(),
                    add_food_num: add_food_num.clone(),
                    default_food_num: default_food_num.clone(),
                    food_num: food_num.clone(),
                    cooking_power_up_effect_list: {
                        let mut v = cooking_power_up_effect_list.to_vec();
                        if initial_pot_up != 0.0 {
                            v[0] += initial_pot_up;
                        }
                        v
                    },
                    remain_food_energy,
                    cooking_list: cooking_results.clone(),
                });
                if sort_by_energy {
                    best_result.sort_by(|a, b| js::cmp_num(b.energy, a.energy).then_with(|| js::cmp_num(b.score, a.score)));
                } else {
                    best_result.sort_by(|a, b| js::cmp_num(b.score, a.score));
                }
                best_result.truncate(10);
                if best_result.len() >= 10 {
                    let last = &best_result[best_result.len() - 1];
                    border_score = if sort_by_energy { last.energy } else { last.score };
                }
            }
            Ok(())
        };

        let mut err: Option<String> = None;
        for_each_combination(input.pickup, input.target_num, &input.top_list, &target_scores, |combination, about| {
            if err.is_some() {
                return;
            }
            if let Err(e) = body(combination, about, &mut pool) {
                err = Some(e);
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
#[derive(Debug, Clone, Default)]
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

/// 本家 simulation.vue の `simulation()`
pub fn run_team_simulation(
    base_config: &Config,
    box_list: &[BoxPokemon],
    evaluate_table: Option<&EvaluateTable>,
    request: &TeamSimulationRequest,
    progress: &(dyn Fn(f64) + Sync),
) -> Result<TeamSimulationResult, String> {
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

    progress(0.0);
    let filtered = filter_pokemon(box_list, &config.simulation.filter).pokemon_list;
    let mut pokemon_list = simulate_box(&config, &filtered, evaluate_table, true)?;
    for r in &mut pokemon_list {
        r.pokemon.sanitize_non_finite();
    }
    progress(1.0 / 9.0);

    let ts = &config.team_simulation;
    let (mut fixed, mut targets, rest) = pick_candidates(&pokemon_list, ts, config.simulation.mode);
    if config.simulation.fix && config.simulation.fix_include_current {
        let mut no_fix_config = config.clone();
        no_fix_config.simulation.fix = false;
        let mut no_fix_list = simulate_box(&no_fix_config, &filtered, evaluate_table, true)?;
        for r in &mut no_fix_list {
            r.pokemon.sanitize_non_finite();
        }
        let (no_fix_fixed, no_fix_targets, _) = pick_candidates(&no_fix_list, ts, config.simulation.mode);
        for p in no_fix_fixed {
            if !fixed.iter().any(|x| same_variant(x, &p)) {
                fixed.push(p);
            }
        }
        for p in no_fix_targets {
            if !targets.iter().any(|x| same_variant(x, &p)) {
                targets.push(p);
            }
        }
    }
    let pickup = 5usize.saturating_sub(fixed.iter().map(|x| x.box_index()).collect::<HashSet<_>>().len());

    // げんき計算のキャッシュを効かせるため、ヒーラー、自身回復、その他の順に並べる
    let truthy = |x: f64| x != 0.0 && !x.is_nan();
    let mut ordered: Vec<SimPokemon> = targets.iter().filter(|p| truthy(p.other_heal)).cloned().collect();
    ordered.extend(targets.iter().filter(|p| !truthy(p.other_heal) && truthy(p.self_heal)).cloned());
    ordered.extend(targets.iter().filter(|p| !truthy(p.other_heal) && !truthy(p.self_heal)).cloned());
    let mut targets = ordered;

    // ヒーラー指定があるのに対象ポケモン(固定枠+候補枠)にいなければ追加
    if ts.require.healer && !fixed.iter().any(is_team_healer) && !targets.iter().any(is_team_healer) {
        match rest.iter().filter(|x| is_team_healer(x)).max_by(|a, b| js::cmp_num(a.score, b.score)) {
            Some(top) => targets.push(top.clone()),
            None => return Ok(TeamSimulationResult { target_day: ts.day, team_list: Vec::new() }),
        }
    }

    // タイプ指定があるのに対象ポケモンがいなければ追加
    for berry in &m.berries {
        if ts.require.type_num.get(&berry.type_name).is_some_and(|n| *n != 0.0 && !n.is_nan())
            && !targets.iter().any(|x| x.base().type_name == berry.type_name)
        {
            match rest.iter().find(|x| x.base().type_name == berry.type_name) {
                Some(top) => targets.push(top.clone()),
                None => return Ok(TeamSimulationResult { target_day: ts.day, team_list: Vec::new() }),
            }
        }
    }

    let target_num = targets.len();

    // 組み合わせを Worker(スレッド)ごとに分割
    let worker_num = config.thread_num();
    let mut params: Vec<(f64, Vec<usize>)> = vec![(0.0, Vec::new()); worker_num];
    if target_num >= pickup {
        for i in 0..=(target_num - pickup) {
            let mut size = 1.0;
            for j in 1..pickup {
                size *= (target_num - i - j) as f64;
                size /= j as f64;
            }
            let min = params.iter_mut().fold(None::<&mut (f64, Vec<usize>)>, |acc, x| match acc {
                Some(a) if a.0 <= x.0 => Some(a),
                _ => Some(x),
            });
            if let Some(min) = min {
                min.0 += size;
                min.1.push(i);
            }
        }
    }
    targets.sort_by(|a, b| js::cmp_num(b.score, a.score));

    let total: f64 = params.iter().map(|x| x.0).sum::<f64>().max(1.0) * fixed.iter().map(|x| x.box_index()).collect::<HashSet<_>>().len().max(1) as f64;
    let done = std::sync::atomic::AtomicUsize::new(0);
    let tick = |n: usize| {
        let d = done.fetch_add(n, std::sync::atomic::Ordering::Relaxed) + n;
        progress(1.0 / 9.0 + d as f64 / total * 8.0 / 9.0);
    };

    let results: Vec<Vec<TeamResult>> = params
        .into_par_iter()
        .map(|(_, top_list)| {
            let input = TeamInput {
                config: &config,
                target_num,
                pickup,
                top_list,
                fixed_pokemon_list: &fixed,
                target_pokemon_list: &targets,
                box_pokemon_list: box_list,
            };
            simulate_team(&input, &tick)
        })
        .collect::<Result<_, _>>()?;
    let mut team_list: Vec<TeamResult> = results.into_iter().flatten().collect();
    if ts.sort_by_energy {
        team_list.sort_by(|a, b| js::cmp_num(b.energy, a.energy).then_with(|| js::cmp_num(b.score, a.score)));
    } else {
        team_list.sort_by(|a, b| js::cmp_num(b.score, a.score));
    }
    team_list.truncate(ts.result_num.max(0.0) as usize);
    progress(1.0);
    Ok(TeamSimulationResult { target_day: ts.day, team_list })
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
}
