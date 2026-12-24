//! チームシミュレーションの永続キャッシュと差分探索エンジン。
//!
//! 既存の `box.json` / `config.json` / `evaluate-table.json` には一切手を入れず、
//! 個体や設定の内容ハッシュ（決定的な FNV-1a 64bit）を用いて独立したキャッシュファイル
//! （`data/team-sim-cache.json`）で永続化する。

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Config;
use crate::data::master;
use crate::evaluate_table::EvaluateTable;
use crate::js;
use crate::sim_pokemon::{BoxPokemon, SimPokemon};
use crate::team_sim::{
    normalize_team_config, prepare_team_candidates, search_teams_bnb, TeamEvalEnv, TeamMember, TeamResult,
    TeamSimulationRequest, TeamSimulationResult,
};

/// キャッシュフォーマットのバージョン。互換性を変えたらインクリメントする。
pub const CACHE_FORMAT_VERSION: u32 = 1;

/// ディスクキャッシュに保持する条件エントリの上限（LRU）
const MAX_CACHE_ENTRIES: usize = 8;

/// 1条件あたりキャッシュに保持する上位チーム数
const CACHE_KEEP_TEAMS: usize = 64;

/// チームシミュレーションの永続キャッシュ
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TeamSimCache {
    pub format_version: u32,
    pub master_version: u64,
    pub entries: Vec<TeamCacheEntry>,
}

impl Default for TeamSimCache {
    fn default() -> Self {
        Self {
            format_version: CACHE_FORMAT_VERSION,
            master_version: current_master_version(),
            entries: Vec::new(),
        }
    }
}

impl TeamSimCache {
    /// フォーマットまたはマスターデータのバージョンが違えば安全に破棄する
    pub fn ensure_valid(&mut self) {
        let mv = current_master_version();
        if self.format_version != CACHE_FORMAT_VERSION || self.master_version != mv {
            self.format_version = CACHE_FORMAT_VERSION;
            self.master_version = mv;
            self.entries.clear();
        }
    }

    fn upsert_entry(&mut self, entry: TeamCacheEntry) {
        self.entries.retain(|e| {
            !(e.full_config_hash == entry.full_config_hash
                && e.fixed_hashes == entry.fixed_hashes
                && e.target_hashes == entry.target_hashes)
        });
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_CACHE_ENTRIES);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamCacheEntry {
    pub full_config_hash: u64,
    pub pre_fb_config_hash: u64,
    pub core_config_hash: u64,
    pub fixed_hashes: Vec<u64>,
    pub target_hashes: Vec<u64>,
    pub keep_n: usize,
    pub top_teams: Vec<CachedTeamRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedTeamRecord {
    pub member_hashes: Vec<u64>,
    pub energy: f64,
    pub score: f64,
}

/// どのキャッシュパスが使われたか
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheHitKind {
    /// 完全一致（上位結果のみ即復元）
    Exact,
    /// FB・現在エナジーのみ変更（順位不変が保証されるため上位結果のみ再計算）
    ScoreOnlyRescore,
    /// キャラ変更・追加・削除の差分探索（変更キャラを含む組み合わせのみ探索＋残存マージ）
    Differential { changed_targets: usize, total_targets: usize },
    /// 条件変更（前回上位チームを初期シードに活用して分枝限定探索）
    SeededFull,
    /// キャッシュミス（通常の分枝限定探索）
    Miss,
}

#[derive(Debug, Clone)]
pub struct CachedTeamSimulationOutcome {
    pub result: TeamSimulationResult,
    pub hit: CacheHitKind,
    pub cache_updated: bool,
}

fn current_master_version() -> u64 {
    let m = master();
    let mut h = FnvHasher::new();
    h.write_u64(m.version.history);
    h.write_u64(m.pokemon.len() as u64);
    h.write_u64(m.foods.len() as u64);
    h.write_u64(m.cookings.len() as u64);
    h.write_u64(m.skills.len() as u64);
    h.finish()
}

/// 決定的な FNV-1a 64bit ハッシャー（プロセス・OS・Rustバージョン間で不変）
struct FnvHasher(u64);

impl FnvHasher {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;

    fn new() -> Self {
        Self(Self::OFFSET)
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_f64(&mut self, v: f64) {
        self.write_u64(js::num_key(v));
    }

    #[inline]
    fn write_bool(&mut self, v: bool) {
        self.write_bytes(&[v as u8]);
    }

    #[inline]
    fn write_str(&mut self, s: &str) {
        self.write_u64(s.len() as u64);
        self.write_bytes(s.as_bytes());
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

fn hash_json_value(h: &mut FnvHasher, v: &Value) {
    match v {
        Value::Null => h.write_bytes(&[0]),
        Value::Bool(b) => {
            h.write_bytes(&[1]);
            h.write_bool(*b);
        }
        Value::Number(n) => {
            h.write_bytes(&[2]);
            h.write_f64(n.as_f64().unwrap_or(0.0));
        }
        Value::String(s) => {
            h.write_bytes(&[3]);
            h.write_str(s);
        }
        Value::Array(arr) => {
            h.write_bytes(&[4]);
            h.write_u64(arr.len() as u64);
            for item in arr {
                hash_json_value(h, item);
            }
        }
        Value::Object(map) => {
            h.write_bytes(&[5]);
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            h.write_u64(keys.len() as u64);
            for k in keys {
                h.write_str(k);
                hash_json_value(h, &map[k]);
            }
        }
    }
}

/// シミュレーション結果に影響する設定のみを正規化してハッシュ化する
fn hash_sim_config(config: &Config, request: &TeamSimulationRequest) -> u64 {
    let mut val = config.to_value();
    if let Value::Object(map) = &mut val {
        // UI表示専用・計算結果に無関係なキーを除外
        map.remove("version");
        map.remove("workerNum");
        map.remove("pokemonList");
        map.remove("pokemonBox");
        map.remove("pokemonEdit");
        map.remove("initSetting");
        map.remove("v");
        if let Some(Value::Object(ts)) = map.get_mut("teamSimulation") {
            ts.remove("resultNum");
        }
    }
    let mut h = FnvHasher::new();
    hash_json_value(&mut h, &val);
    h.write_bool(config.kaihou_evaluate);
    h.write_u64(match config.all_specialty {
        None => 0,
        Some(crate::config::AllSpecialtyMode::Max) => 1,
        Some(crate::config::AllSpecialtyMode::Berry) => 2,
        Some(crate::config::AllSpecialtyMode::Food) => 3,
        Some(crate::config::AllSpecialtyMode::Skill) => 4,
        Some(crate::config::AllSpecialtyMode::None) => 5,
    });
    h.write_bool(request.target_day.is_some());
    h.write_f64(request.target_day.unwrap_or(-1.0));
    h.write_bool(request.until_sunday);
    h.write_f64(request.target_hour);
    h.write_f64(request.initial_cooking_change);
    h.write_f64(request.initial_cooking_power_up);
    h.write_f64(request.before_energy);
    h.finish()
}

fn compute_config_hashes(config: &Config, request: &TeamSimulationRequest) -> (u64, u64, u64) {
    let full = hash_sim_config(config, request);

    // FB と before_energy のみを除いたハッシュ
    let mut pre_fb_cfg = config.clone();
    for fs in pre_fb_cfg.simulation.field_settings.values_mut() {
        fs.bonus = 0.0;
    }
    pre_fb_cfg.team_simulation.before_energy = Some(0.0);
    let mut pre_fb_req = request.clone();
    pre_fb_req.before_energy = 0.0;
    let pre_fb = hash_sim_config(&pre_fb_cfg, &pre_fb_req);

    // さらに料理設定・かけら倍率・並び順・初期バフを除いたコアハッシュ（シード再利用用）
    let mut core_cfg = pre_fb_cfg;
    core_cfg.simulation.cooking_type = None;
    core_cfg.simulation.cooking_weight = 1.0;
    core_cfg.simulation.pot_size = 0.0;
    core_cfg.simulation.enable_cooking.clear();
    core_cfg.simulation.cooking_settings.clear();
    core_cfg.simulation.remain_food_mode = 0.0;
    core_cfg.simulation.remain_food_rate = 0.0;
    core_cfg.simulation.shard_weight = 0.0;
    core_cfg.food_default_num.clear();
    core_cfg.food_unlimited = false;
    core_cfg.team_simulation.cooking_num = 0.0;
    core_cfg.team_simulation.initial_cooking_change = None;
    core_cfg.team_simulation.initial_cooking_power_up = None;
    core_cfg.team_simulation.sort_by_energy = false;
    let mut core_req = pre_fb_req;
    core_req.initial_cooking_change = 0.0;
    core_req.initial_cooking_power_up = 0.0;
    let core = hash_sim_config(&core_cfg, &core_req);

    (full, pre_fb, core)
}

/// `SimPokemon` の内容ハッシュ（`box_index` に依存しないため、別個体の削除でインデックスがずれても不変）
fn sim_pokemon_base_hash(p: &SimPokemon) -> u64 {
    let mut h = FnvHasher::new();
    h.write_u64(p.base as u64);
    h.write_f64(p.lv);
    h.write_bool(p.skill_lv.is_some());
    h.write_f64(p.skill_lv.unwrap_or(0.0));
    h.write_f64(p.fixed_skill_lv);
    h.write_u64(p.sub_skill_mask as u64);
    h.write_u64(p.nature.map_or(u64::MAX, |x| x as u64));
    h.write_bool(p.sleep_time.is_some());
    h.write_f64(p.sleep_time.unwrap_or(0.0));
    h.write_bool(p.bag_over_operation);
    h.write_f64(p.use_candy);
    h.write_f64(p.use_shard);
    h.write_u64(p.food_list.len() as u64);
    for f in &p.food_list {
        h.write_u64(f.food as u64);
        h.write_f64(f.num);
        h.write_f64(f.energy);
    }
    h.write_f64(p.berry_energy);
    h.write_f64(p.berry_num);
    h.write_f64(p.food_rate);
    h.write_f64(p.skill_rate);
    h.write_f64(p.ceil_skill_rate);
    h.write_f64(p.bag);
    h.write_f64(p.speed);
    h.write_f64(p.energy_per_day);
    h.write_f64(p.b_ep_d);
    h.write_f64(p.f_ep_d);
    h.write_f64(p.shard);
    h.write_f64(p.self_heal);
    h.write_f64(p.other_heal);
    if let Some(bx) = &p.box_pokemon {
        h.write_bool(bx.fix.is_some());
        h.write_f64(bx.fix.unwrap_or(0.0));
    }
    h.finish()
}

/// 候補リスト各要素に一意な内容ハッシュを付与する（同内容の別個体には出現順番号を混ぜて区別）
fn compute_variant_hashes(list: &[SimPokemon]) -> Vec<u64> {
    let mut occ: HashMap<u64, u64> = HashMap::with_capacity(list.len());
    list.iter()
        .map(|p| {
            let base = sim_pokemon_base_hash(p);
            let n = occ.entry(base).or_insert(0);
            let cur = *n;
            *n += 1;
            if cur == 0 {
                base
            } else {
                let mut h = FnvHasher::new();
                h.write_u64(base);
                h.write_u64(cur);
                h.finish()
            }
        })
        .collect()
}

/// `TeamResult` からキャッシュ保存用の `CachedTeamRecord` を作る
fn team_result_to_record(
    r: &TeamResult,
    pool: &[SimPokemon],
    pool_hashes: &[u64],
) -> Option<CachedTeamRecord> {
    let mut used = [false; 5];
    let mut used_indices: Vec<usize> = Vec::with_capacity(5);
    let mut member_hashes = Vec::with_capacity(5);

    for m in &r.pokemon_list {
        let TeamMember::Pokemon { pokemon, .. } = m else {
            continue;
        };
        let found = pool.iter().enumerate().position(|(idx, cand)| {
            !used_indices.contains(&idx)
                && cand.box_index() == pokemon.box_index()
                && cand.base == pokemon.base
                && cand.bag_over_operation == pokemon.bag_over_operation
                && cand.lv == pokemon.lv
                && cand.fixed_skill_lv == pokemon.fixed_skill_lv
                && cand.sub_skill_mask == pokemon.sub_skill_mask
                && cand.sleep_time == pokemon.sleep_time
        })?;
        used_indices.push(found);
        if used_indices.len() <= used.len() {
            used[used_indices.len() - 1] = true;
        }
        member_hashes.push(pool_hashes[found]);
    }
    Some(CachedTeamRecord {
        member_hashes,
        energy: r.energy,
        score: r.score,
    })
}

/// `CachedTeamRecord` のメンバーハッシュ列を現在の `pool` インデックス列へ解決する
fn resolve_record_members(
    rec: &CachedTeamRecord,
    hash_to_pool: &HashMap<u64, usize>,
) -> Option<Vec<usize>> {
    let mut members = Vec::with_capacity(rec.member_hashes.len());
    for &h in &rec.member_hashes {
        let &idx = hash_to_pool.get(&h)?;
        if members.contains(&idx) {
            return None;
        }
        members.push(idx);
    }
    Some(members)
}

fn sort_and_dedup_results(
    results: &mut Vec<TeamResult>,
    pool: &[SimPokemon],
    pool_hashes: &[u64],
    sort_by_energy: bool,
    limit: usize,
) {
    if sort_by_energy {
        results.sort_by(|a, b| js::cmp_num(b.energy, a.energy).then_with(|| js::cmp_num(b.score, a.score)));
    } else {
        results.sort_by(|a, b| js::cmp_num(b.score, a.score));
    }
    let mut seen: HashSet<Vec<u64>> = HashSet::with_capacity(results.len());
    results.retain(|r| {
        if let Some(rec) = team_result_to_record(r, pool, pool_hashes) {
            let mut key = rec.member_hashes;
            key.sort_unstable();
            seen.insert(key)
        } else {
            true
        }
    });
    results.truncate(limit);
}

/// 永続キャッシュと差分探索を使ってチームシミュレーションを実行する。
/// 結果は常にキャッシュなしの `run_team_simulation` と厳密に一致する。
pub fn run_team_simulation_cached(
    base_config: &Config,
    box_list: &[BoxPokemon],
    evaluate_table: Option<&EvaluateTable>,
    request: &TeamSimulationRequest,
    cache: &mut TeamSimCache,
    progress: &(dyn Fn(f64) + Sync),
) -> Result<CachedTeamSimulationOutcome, String> {
    cache.ensure_valid();
    let config = normalize_team_config(base_config, request);
    let sort_by_energy = config.team_simulation.sort_by_energy;
    let result_num = config.team_simulation.result_num.max(0.0) as usize;
    let keep_n = result_num.max(CACHE_KEEP_TEAMS);

    progress(0.0);
    let Some((fixed, targets, pickup)) = prepare_team_candidates(&config, box_list, evaluate_table)? else {
        progress(1.0);
        return Ok(CachedTeamSimulationOutcome {
            result: TeamSimulationResult { target_day: config.team_simulation.day, team_list: Vec::new() },
            hit: CacheHitKind::Miss,
            cache_updated: false,
        });
    };
    progress(1.0 / 9.0);

    let (full_hash, pre_fb_hash, core_hash) = compute_config_hashes(&config, request);
    let fixed_hashes = compute_variant_hashes(&fixed);
    let target_hashes = compute_variant_hashes(&targets);
    let mut sorted_fixed_hashes = fixed_hashes.clone();
    sorted_fixed_hashes.sort_unstable();
    let mut sorted_target_hashes = target_hashes.clone();
    sorted_target_hashes.sort_unstable();

    let pool: Vec<SimPokemon> = fixed.iter().chain(&targets).cloned().collect();
    let mut pool_hashes: Vec<u64> = Vec::with_capacity(pool.len());
    pool_hashes.extend_from_slice(&fixed_hashes);
    pool_hashes.extend_from_slice(&target_hashes);
    let hash_to_pool: HashMap<u64, usize> = pool_hashes.iter().enumerate().map(|(i, &h)| (h, i)).collect();

    // 1. 完全一致キャッシュのチェック
    if let Some(entry_idx) = cache.entries.iter().position(|e| {
        e.full_config_hash == full_hash
            && e.fixed_hashes == sorted_fixed_hashes
            && e.target_hashes == sorted_target_hashes
            && e.keep_n >= result_num
    }) {
        let entry = cache.entries[entry_idx].clone();
        let mut env = TeamEvalEnv::new(&config, pool.clone(), box_list);
        let mut restored = Vec::with_capacity(result_num);
        for rec in entry.top_teams.iter().take(result_num) {
            if let Some(members) = resolve_record_members(rec, &hash_to_pool)
                && let Some(res) = env.evaluate_members(&members, -1.0)?
            {
                restored.push(res);
            }
        }
        if restored.len() == entry.top_teams.len().min(result_num) {
            // LRU 先頭へ移動
            if entry_idx > 0 {
                let e = cache.entries.remove(entry_idx);
                cache.entries.insert(0, e);
            }
            progress(1.0);
            return Ok(CachedTeamSimulationOutcome {
                result: TeamSimulationResult { target_day: config.team_simulation.day, team_list: restored },
                hit: CacheHitKind::Exact,
                cache_updated: false,
            });
        }
    }

    // 2. FB・現在エナジーのみ変更の厳密高速パス（順位不変が数学的に保証される条件のみ）
    if (sort_by_energy || config.team_simulation.score_weights.shard == 0.0)
        && let Some(entry) = cache.entries.iter().find(|e| {
            e.pre_fb_config_hash == pre_fb_hash
                && e.fixed_hashes == sorted_fixed_hashes
                && e.target_hashes == sorted_target_hashes
                && e.keep_n >= result_num
        })
    {
        let mut env = TeamEvalEnv::new(&config, pool.clone(), box_list);
        let mut restored = Vec::with_capacity(entry.top_teams.len());
        let mut ok = true;
        for rec in &entry.top_teams {
            if let Some(members) = resolve_record_members(rec, &hash_to_pool) {
                if let Some(res) = env.evaluate_members(&members, -1.0)? {
                    restored.push(res);
                }
            } else {
                ok = false;
                break;
            }
        }
        if ok && restored.len() >= entry.top_teams.len().min(result_num) {
            sort_and_dedup_results(&mut restored, &pool, &pool_hashes, sort_by_energy, keep_n);
            let top_records: Vec<CachedTeamRecord> = restored
                .iter()
                .filter_map(|r| team_result_to_record(r, &pool, &pool_hashes))
                .collect();
            cache.upsert_entry(TeamCacheEntry {
                full_config_hash: full_hash,
                pre_fb_config_hash: pre_fb_hash,
                core_config_hash: core_hash,
                fixed_hashes: sorted_fixed_hashes,
                target_hashes: sorted_target_hashes,
                keep_n,
                top_teams: top_records,
            });
            restored.truncate(result_num);
            progress(1.0);
            return Ok(CachedTeamSimulationOutcome {
                result: TeamSimulationResult { target_day: config.team_simulation.day, team_list: restored },
                hit: CacheHitKind::ScoreOnlyRescore,
                cache_updated: true,
            });
        }
    }

    // 3. キャラ変更・追加・削除の差分探索パス
    if let Some(entry) = cache
        .entries
        .iter()
        .find(|e| e.full_config_hash == full_hash && e.fixed_hashes == sorted_fixed_hashes && e.keep_n >= result_num)
        .cloned()
    {
        let prev_set: HashSet<u64> = entry.target_hashes.iter().copied().collect();
        let changed_flags: Vec<bool> = target_hashes.iter().map(|h| !prev_set.contains(h)).collect();
        let changed_count = changed_flags.iter().filter(|&&b| b).count();

        // 削除/変更されずに残存した前回上位チームを解決
        let surviving_members: Vec<Vec<usize>> = entry
            .top_teams
            .iter()
            .filter_map(|rec| resolve_record_members(rec, &hash_to_pool))
            .collect();

        // 残存チームが result_num 件以上あれば、変更キャラを含まない領域の上位 result_num 件は厳密に確定している！
        // （かつ変更が全体の半分未満のとき差分探索が圧倒的に有利）
        if surviving_members.len() >= result_num && (changed_count == 0 || changed_count * 2 < targets.len().max(1)) {
            let mut env = TeamEvalEnv::new(&config, pool.clone(), box_list);
            let mut merged: Vec<TeamResult> = Vec::with_capacity(keep_n);
            for members in &surviving_members {
                if let Some(res) = env.evaluate_members(members, -1.0)? {
                    merged.push(res);
                }
            }
            sort_and_dedup_results(&mut merged, &pool, &pool_hashes, sort_by_energy, keep_n);

            if merged.len() >= result_num {
                if changed_count > 0 {
                    // 残存の result_num 番目のスコアを初期ボーダーにして、変更キャラを含む組み合わせだけ探索
                    let border_idx = (result_num.saturating_sub(1)).min(merged.len() - 1);
                    let surviving_border = if sort_by_energy {
                        merged[border_idx].energy
                    } else {
                        merged[border_idx].score
                    };
                    let delta_results = search_teams_bnb(
                        &config,
                        &fixed,
                        &targets,
                        box_list,
                        pickup,
                        keep_n,
                        Some(&changed_flags),
                        &[],
                        surviving_border,
                        progress,
                    )?;
                    merged.extend(delta_results);
                    sort_and_dedup_results(&mut merged, &pool, &pool_hashes, sort_by_energy, keep_n);
                }

                let top_records: Vec<CachedTeamRecord> = merged
                    .iter()
                    .filter_map(|r| team_result_to_record(r, &pool, &pool_hashes))
                    .collect();
                cache.upsert_entry(TeamCacheEntry {
                    full_config_hash: full_hash,
                    pre_fb_config_hash: pre_fb_hash,
                    core_config_hash: core_hash,
                    fixed_hashes: sorted_fixed_hashes,
                    target_hashes: sorted_target_hashes,
                    keep_n,
                    top_teams: top_records,
                });
                merged.truncate(result_num);
                progress(1.0);
                return Ok(CachedTeamSimulationOutcome {
                    result: TeamSimulationResult { target_day: config.team_simulation.day, team_list: merged },
                    hit: CacheHitKind::Differential { changed_targets: changed_count, total_targets: targets.len() },
                    cache_updated: true,
                });
            }
        }
    }

    // 4. 条件変更時：固定枠が一致しコア条件が近いエントリから初期シードチームを抽出して分枝限定を加速
    let mut seed_members: Vec<Vec<usize>> = Vec::new();
    if let Some(entry) = cache
        .entries
        .iter()
        .find(|e| e.core_config_hash == core_hash && e.fixed_hashes == sorted_fixed_hashes)
        .or_else(|| cache.entries.iter().find(|e| e.fixed_hashes == sorted_fixed_hashes))
    {
        for rec in &entry.top_teams {
            if let Some(members) = resolve_record_members(rec, &hash_to_pool) {
                seed_members.push(members);
            }
        }
    }
    let hit = if seed_members.is_empty() { CacheHitKind::Miss } else { CacheHitKind::SeededFull };

    let mut team_list = search_teams_bnb(
        &config,
        &fixed,
        &targets,
        box_list,
        pickup,
        keep_n,
        None,
        &seed_members,
        -1.0,
        progress,
    )?;
    sort_and_dedup_results(&mut team_list, &pool, &pool_hashes, sort_by_energy, keep_n);

    let top_records: Vec<CachedTeamRecord> = team_list
        .iter()
        .filter_map(|r| team_result_to_record(r, &pool, &pool_hashes))
        .collect();
    cache.upsert_entry(TeamCacheEntry {
        full_config_hash: full_hash,
        pre_fb_config_hash: pre_fb_hash,
        core_config_hash: core_hash,
        fixed_hashes: sorted_fixed_hashes,
        target_hashes: sorted_target_hashes,
        keep_n,
        top_teams: top_records,
    });
    team_list.truncate(result_num);
    progress(1.0);
    Ok(CachedTeamSimulationOutcome {
        result: TeamSimulationResult { target_day: config.team_simulation.day, team_list },
        hit,
        cache_updated: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team_sim::run_team_simulation;

    fn sample_box() -> Vec<BoxPokemon> {
        let golden: Value =
            serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/box.json")).unwrap()).unwrap();
        let mut box_list: Vec<BoxPokemon> = serde_json::from_value(golden["box"].clone()).unwrap();
        for (i, b) in box_list.iter_mut().enumerate() {
            b.index = i;
        }
        box_list
    }

    fn base_req() -> TeamSimulationRequest {
        TeamSimulationRequest {
            target_day: None,
            until_sunday: false,
            target_hour: 24.0,
            initial_cooking_change: 0.0,
            initial_cooking_power_up: 0.0,
            before_energy: 0.0,
        }
    }

    fn assert_same_top(a: &TeamSimulationResult, b: &TeamSimulationResult) {
        assert_eq!(a.team_list.len(), b.team_list.len());
        for (x, y) in a.team_list.iter().zip(&b.team_list) {
            assert!((x.score - y.score).abs() < 1e-6, "score mismatch: {} vs {}", x.score, y.score);
            assert!((x.energy - y.energy).abs() < 1e-6, "energy mismatch: {} vs {}", x.energy, y.energy);
        }
    }

    #[test]
    fn cached_exact_differential_and_fb_rescore_match_full_simulation() {
        let mut config = Config::default_config();
        // テストを高速にするため候補数を抑える
        config.team_simulation.max_rank_berry = 4.0;
        config.team_simulation.max_rank_food = 4.0;
        config.team_simulation.max_rank_all = 4.0;
        config.team_simulation.max_rank_not_support = 4.0;
        config.team_simulation.result_num = 5.0;
        let req = base_req();
        let mut box_list = sample_box();

        let mut cache = TeamSimCache::default();

        // 1. 初回（Miss）
        let o1 = run_team_simulation_cached(&config, &box_list, None, &req, &mut cache, &|_| {}).unwrap();
        assert_eq!(o1.hit, CacheHitKind::Miss);
        let full1 = run_team_simulation(&config, &box_list, None, &req, &|_| {}).unwrap();
        assert_same_top(&o1.result, &full1);

        // 2. ディスク永続化ラウンドトリップ後の完全一致（Exact）
        let json = serde_json::to_string(&cache).unwrap();
        let mut cache: TeamSimCache = serde_json::from_str(&json).unwrap();
        let o2 = run_team_simulation_cached(&config, &box_list, None, &req, &mut cache, &|_| {}).unwrap();
        assert_eq!(o2.hit, CacheHitKind::Exact);
        assert_same_top(&o2.result, &full1);

        // 3. 候補に入っている1匹（5位チームのメンバー）のLvを変更 → Differential ヒットかつ厳密一致
        let target_box_idx = o1
            .result
            .team_list
            .last()
            .and_then(|t| {
                t.pokemon_list.iter().find_map(|m| match m {
                    TeamMember::Pokemon { pokemon, .. } => pokemon.box_index(),
                    _ => None,
                })
            })
            .unwrap();
        let orig_lv = box_list[target_box_idx].lv;
        box_list[target_box_idx].lv = if orig_lv < 57.0 { orig_lv + 3.0 } else { orig_lv - 3.0 };
        let o3 = run_team_simulation_cached(&config, &box_list, None, &req, &mut cache, &|_| {}).unwrap();
        assert!(matches!(o3.hit, CacheHitKind::Differential { .. }), "expected Differential, got {:?}", o3.hit);
        let full3 = run_team_simulation(&config, &box_list, None, &req, &|_| {}).unwrap();
        assert_same_top(&o3.result, &full3);

        // 4. フィールドボーナス変更（score_weights.shard=0 で厳密ScoreOnlyRescore）
        let mut fb_cfg = config.clone();
        fb_cfg.team_simulation.score_weights.shard = 0.0;
        let _ = run_team_simulation_cached(&fb_cfg, &box_list, None, &req, &mut cache, &|_| {}).unwrap();
        fb_cfg.simulation.field_setting_mut().bonus = 60.0;
        let o4 = run_team_simulation_cached(&fb_cfg, &box_list, None, &req, &mut cache, &|_| {}).unwrap();
        assert_eq!(o4.hit, CacheHitKind::ScoreOnlyRescore);
        let full4 = run_team_simulation(&fb_cfg, &box_list, None, &req, &|_| {}).unwrap();
        assert_same_top(&o4.result, &full4);
    }

    #[test]
    fn fixing_a_non_top_pokemon_never_reuses_unfixed_seed_teams() {
        let mut config = Config::default_config();
        config.team_simulation.max_rank_berry = 4.0;
        config.team_simulation.max_rank_food = 4.0;
        config.team_simulation.max_rank_all = 4.0;
        config.team_simulation.max_rank_not_support = 4.0;
        config.team_simulation.result_num = 5.0;
        let req = base_req();
        let mut box_list = sample_box();
        let mut cache = TeamSimCache::default();

        // 1. 未固定で実行してキャッシュに保存
        let unfixed = run_team_simulation_cached(&config, &box_list, None, &req, &mut cache, &|_| {}).unwrap();
        let top_indices: HashSet<usize> = unfixed
            .result
            .team_list
            .iter()
            .flat_map(|t| {
                t.pokemon_list.iter().filter_map(|m| match m {
                    TeamMember::Pokemon { pokemon, .. } => pokemon.box_index(),
                    _ => None,
                })
            })
            .collect();

        // 2. 上位チームに含まれていない個体を固定して再実行
        let fix_idx = (0..box_list.len())
            .find(|i| !top_indices.contains(i) && box_list[*i].fix.is_none())
            .expect("上位チーム外の個体が見つかること");
        box_list[fix_idx].fix = Some(1.0);

        let fixed_out = run_team_simulation_cached(&config, &box_list, None, &req, &mut cache, &|_| {}).unwrap();
        assert_eq!(fixed_out.hit, CacheHitKind::Miss);
        assert!(!fixed_out.result.team_list.is_empty());
        for team in &fixed_out.result.team_list {
            let has_fixed = team.pokemon_list.iter().any(|m| match m {
                TeamMember::Pokemon { pokemon, .. } => pokemon.box_index() == Some(fix_idx),
                _ => false,
            });
            assert!(has_fixed, "固定した個体(index={fix_idx})がチームに含まれていません");
        }

        let full_fixed = run_team_simulation(&config, &box_list, None, &req, &|_| {}).unwrap();
        assert_same_top(&fixed_out.result, &full_fixed);
    }
}
