//! 速度確認: cargo run -p pokesle-core --release --example bench
use std::time::Instant;

use pokesle_core::config::Config;
use pokesle_core::evaluate_table::simulate_evaluate_table;
use pokesle_core::sim_cache::{run_team_simulation_cached, TeamSimCache};
use pokesle_core::sim_pokemon::BoxPokemon;
use pokesle_core::team_sim::{run_team_simulation, TeamMember, TeamSimulationRequest};

fn main() {
    let golden: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string("crates/pokesle-core/tests/golden/box.json").unwrap()).unwrap();
    let mut box_list: Vec<BoxPokemon> = serde_json::from_value(golden["box"].clone()).unwrap();
    for (i, b) in box_list.iter_mut().enumerate() {
        b.index = i;
    }
    let mut config = Config::default_config();
    config.worker_num = std::thread::available_parallelism().map(|n| n.get() as f64).unwrap_or(4.0);
    println!("threads={} box={}", config.worker_num, box_list.len());

    let t = Instant::now();
    let request = TeamSimulationRequest { target_day: None, until_sunday: false, target_hour: 24.0, initial_cooking_change: 0.0, initial_cooking_power_up: 0.0, before_energy: 0.0 };
    let r = run_team_simulation(&config, &box_list, None, &request, &|_| {}).unwrap();
    println!("team (cold): {:.2}s best={:.0}", t.elapsed().as_secs_f64(), r.team_list[0].score);

    let mut cache = TeamSimCache::default();
    let t = Instant::now();
    let o1 = run_team_simulation_cached(&config, &box_list, None, &request, &mut cache, &|_| {}).unwrap();
    println!("cached (1st {:?}): {:.2}s best={:.0}", o1.hit, t.elapsed().as_secs_f64(), o1.result.team_list[0].score);

    let t = Instant::now();
    let o2 = run_team_simulation_cached(&config, &box_list, None, &request, &mut cache, &|_| {}).unwrap();
    println!("cached (exact {:?}): {:.4}s best={:.0}", o2.hit, t.elapsed().as_secs_f64(), o2.result.team_list[0].score);

    if let Some(idx) = o1.result.team_list.last().and_then(|team| {
        team.pokemon_list.iter().find_map(|m| match m {
            TeamMember::Pokemon { pokemon, .. } => pokemon.box_index(),
            _ => None,
        })
    }) {
        let mut modified = box_list.clone();
        modified[idx].lv = if modified[idx].lv < 57.0 { modified[idx].lv + 3.0 } else { modified[idx].lv - 3.0 };
        let t = Instant::now();
        let o3 = run_team_simulation_cached(&config, &modified, None, &request, &mut cache, &|_| {}).unwrap();
        println!("cached (1-pokemon diff {:?}): {:.3}s best={:.0}", o3.hit, t.elapsed().as_secs_f64(), o3.result.team_list[0].score);
    }

    if std::env::args().any(|a| a == "--table") {
        let t = Instant::now();
        let table = simulate_evaluate_table(&config, &()).unwrap();
        println!("evaluate table: {:.2}s pokemon={}", t.elapsed().as_secs_f64(), table.pokemon.len());
    }
}
