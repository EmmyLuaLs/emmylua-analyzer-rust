//! Repeatable synthetic benchmark for the incremental edit path.
//!
//! Run with:
//! `cargo test --release -p emmylua_code_analysis --test bench_incremental_edit -- --ignored --nocapture`
//!
//! Workloads:
//! - leaf: edit one independent module in a workspace of N generated modules
//! - consumer: edit one module that requires a shared module
//! - hub: edit the shared module required by N consumers
//! - wide-owner: edit a single module that contributes N methods to one owner

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use emmylua_code_analysis::{EmmyLuaAnalysis, Emmyrc, file_path_to_uri};

struct Bench {
    analysis: EmmyLuaAnalysis,
    root: PathBuf,
}

impl Bench {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join("emmylua-bench").join(name);
        let mut analysis = EmmyLuaAnalysis::new();
        analysis.update_config(Arc::new(Emmyrc::default()));
        analysis.add_main_workspace(root.clone());
        Self { analysis, root }
    }
}

fn module_text(index: usize) -> String {
    format!(
        "---@class BenchC{index}\n\
         ---@field value integer\n\
         local BenchC{index} = {{}}\n\
         function BenchC{index}.get(self)\n\
             return self.value\n\
         end\n\
         return BenchC{index}\n"
    )
}

fn shared_text() -> &'static str {
    "---@class Shared\n\
     local Shared = {}\n\
     ---@field x integer\n\
     function Shared.get(self)\n\
         return self.x\n\
     end\n\
     return Shared\n"
}

fn leaf_bench(files: usize) -> (Duration, Duration) {
    let mut bench = Bench::new(&format!("leaf-{files}"));
    let mut inputs = Vec::with_capacity(files);
    for index in 0..files {
        let uri = file_path_to_uri(&bench.root.join(format!("mod{index}.lua"))).expect("test uri");
        inputs.push((uri, Some(module_text(index))));
    }
    let start = Instant::now();
    bench.analysis.update_files_by_uri(inputs.clone());
    let initial = start.elapsed();

    let (uri, text) = &inputs[files / 2];
    let edits = 20;
    let start = Instant::now();
    for edit in 0..edits {
        let new_text = format!("{}\n-- edit {edit}\n", text.as_ref().expect("text"));
        let _ = bench.analysis.update_file_by_uri(uri, Some(new_text));
    }
    (initial, start.elapsed() / edits as u32)
}

fn consumer_hub_bench(consumers: usize) -> (Duration, Duration, Duration) {
    let mut bench = Bench::new(&format!("consumer-{consumers}"));
    let shared_uri = file_path_to_uri(&bench.root.join("shared.lua")).expect("test uri");
    let shared = shared_text().to_string();
    let mut inputs = vec![(shared_uri.clone(), Some(shared.clone()))];
    for index in 0..consumers {
        let uri =
            file_path_to_uri(&bench.root.join(format!("consumer{index}.lua"))).expect("test uri");
        inputs.push((
            uri,
            Some(
                "local S = require(\"shared\")\n\
                 local value = S.get(S)\n\
                 ---@type integer\n\
                 local extra = nil\n\
                 return value\n"
                    .to_string(),
            ),
        ));
    }
    let start = Instant::now();
    bench.analysis.update_files_by_uri(inputs.clone());
    let initial = start.elapsed();

    let edits = 20;
    let start = Instant::now();
    for edit in 0..edits {
        let new_text = format!("{}\n-- edit {edit}\n", inputs[1].1.as_ref().expect("text"));
        let _ = bench
            .analysis
            .update_file_by_uri(&inputs[1].0, Some(new_text));
    }
    let consumer_edit = start.elapsed() / edits;

    let hub_edits = 10;
    let start = Instant::now();
    for edit in 0..hub_edits {
        let new_text = format!("{shared}\n-- edit {edit}\n");
        let _ = bench
            .analysis
            .update_file_by_uri(&shared_uri, Some(new_text));
    }
    (initial, consumer_edit, start.elapsed() / hub_edits)
}

fn batch_leaf_bench(files: usize, batch: usize) -> (Duration, Duration) {
    let mut bench = Bench::new(&format!("batch-{files}-{batch}"));
    let mut inputs = Vec::with_capacity(files);
    for index in 0..files {
        let uri = file_path_to_uri(&bench.root.join(format!("mod{index}.lua"))).expect("test uri");
        inputs.push((uri, Some(module_text(index))));
    }
    let start = Instant::now();
    bench.analysis.update_files_by_uri(inputs.clone());
    let initial = start.elapsed();

    let batches = 10;
    let start = Instant::now();
    for edit in 0..batches {
        let changes = inputs[..batch]
            .iter()
            .map(|(uri, text)| {
                (
                    uri.clone(),
                    Some(format!(
                        "{}\n-- batch {edit}\n",
                        text.as_ref().expect("text")
                    )),
                )
            })
            .collect();
        let _ = bench.analysis.update_files_by_uri(changes);
    }
    (initial, start.elapsed() / batches)
}

fn wide_owner_bench(members: usize) -> (Duration, Duration) {
    let mut bench = Bench::new(&format!("wide-owner-{members}"));
    let uri = file_path_to_uri(&bench.root.join("big.lua")).expect("test uri");
    let mut text = String::from("---@class Big\nlocal Big = {}\n");
    for index in 0..members {
        text.push_str(&format!("function Big.f{index}(self) return self end\n"));
    }
    text.push_str("return Big\n");

    let start = Instant::now();
    let _ = bench.analysis.update_file_by_uri(&uri, Some(text.clone()));
    let initial = start.elapsed();
    let edits = 5;
    let start = Instant::now();
    for edit in 0..edits {
        let _ = bench
            .analysis
            .update_file_by_uri(&uri, Some(format!("{}\n-- edit {edit}\n", text)));
    }
    (initial, start.elapsed() / edits)
}

#[test]
#[ignore = "performance benchmark; run explicitly with --ignored --nocapture"]
fn bench_incremental_edit() {
    println!("workload\tfiles\tinitial\tper_edit");
    for files in [200usize, 600, 1200] {
        let (initial, edit) = leaf_bench(files);
        println!("leaf\t{files}\t{initial:.2?}\t{edit:.2?}");
    }
    for consumers in [200usize, 600, 1200] {
        let (initial, consumer_edit, hub_edit) = consumer_hub_bench(consumers);
        println!("consumer\t{consumers}\t{initial:.2?}\t{consumer_edit:.2?}");
        println!("hub\t{consumers}\t-\t{hub_edit:.2?}");
    }
    for members in [200usize, 600, 1200] {
        let (initial, edit) = wide_owner_bench(members);
        println!("wide-owner\t{members}\t{initial:.2?}\t{edit:.2?}");
    }
    let (initial, batch) = batch_leaf_bench(1200, 20);
    println!("batch-20\t1200\t{initial:.2?}\t{batch:.2?}");
}
