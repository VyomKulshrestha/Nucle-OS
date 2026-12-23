//! `nucle plan` lists what `nucle run` does, in the order it does it.

use nucle_lang::{compile_for_simulation, SimulationStep};

const POOLS: &str = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }
pool cold: DnaPool { codec: Ternary, redundancy: 4x, profile: Twist }
fn note(s: Str) returns Void { }
";

fn plan(source: &str) -> Vec<String> {
    let source = format!("{POOLS}{source}");
    let plan = compile_for_simulation(&source).unwrap_or_else(|e| panic!("{e}\n{source}"));
    plan.steps
        .into_iter()
        .filter_map(|step| match step {
            SimulationStep::Store { file, pool, hardware_free, .. } => Some(format!("{}store {file} into {pool}", if hardware_free { "simulate " } else { "" })),
            SimulationStep::Delete { file, pool, .. } => Some(format!("delete {file} from {pool}")),
            SimulationStep::Retrieve { pool, .. } => Some(format!("retrieve from {pool}")),
            SimulationStep::ProbabilisticBinding { name, .. } => Some(format!("bind {name}")),
            SimulationStep::Pool { .. } => None,
        })
        .collect()
}

fn lists(source: &str, steps: &[&str]) {
    assert_eq!(plan(source), steps, "{source}");
}

/// Statements came first and everything reached through a `let` after them.
#[test]
fn steps_come_in_the_order_they_run() {
    lists(
        "let one: Result<DnaFile, Str> = store \"1.txt\" into hot\nstore \"2.txt\" into hot\nlet noisy: Pool<Illumina> = simulate hot under Illumina\nlet two: Void = again()\nretrieve from hot\nfn again() returns Void {\n    store \"3.txt\" into cold\n    let x: Result<Void, Str> = delete \"1.txt\" from hot confirm physical_key\n    pipeline p { encode \"4.txt\" using Ternary, protect with redundancy 4x, store into hot, verify roundtrip }\n}\ndelete \"2.txt\" from hot confirm physical_key\n",
        &["store 1.txt into hot", "store 2.txt into hot", "bind noisy", "store 3.txt into cold", "delete 1.txt from hot", "store 4.txt into hot", "retrieve from hot", "delete 2.txt from hot"],
    );
}

/// Operations in arguments, and statements in a function, were left out.
#[test]
fn an_operation_is_listed_wherever_it_is_written() {
    lists(
        "fn kept(r: Result<DnaFile, Str>) returns Void {\n    store \"after.txt\" into cold\n}\nfn gone(r: Result<Void, Str>) returns Void { }\nlet x: Void = kept(store \"a.txt\" into hot)\nlet y: Void = gone(delete \"a.txt\" from hot confirm physical_key)\nlet c: Fn() -> Void = fn() -> Void {\n    store \"c.txt\" into hot\n}\nlet z: Void = c()\n",
        &["store a.txt into hot", "store after.txt into cold", "delete a.txt from hot", "store c.txt into hot"],
    );
    lists("let c: Fn() -> Void = fn() -> Void {\n    store \"never.txt\" into hot\n}\nfn f() returns Void {\n    store \"never.txt\" into hot\n}\n", &[]);
}

/// A step names the file and the pool a run would work on, not the parameters.
#[test]
fn a_parameter_is_listed_as_what_it_stands_for() {
    lists(
        "fn put<P>(name: File, target: Pool<P>) returns Result<DnaFile, Str> {\n    let r: Result<DnaFile, Str> = store name into target\n}\nfn both(name: File) returns Result<DnaFile, Str> {\n    let first: DnaFile = put(name, hot)?\n    let second: DnaFile = (store first into cold)?\n}\nlet again: Pool<Twist> = cold\nlet path: File = \"a.txt\"\nlet x: Result<DnaFile, Str> = both(path)\nstore \"b.txt\" into again\nfor f in [\"c.txt\", \"d.txt\"] {\n    simulate store f into hot\n}\n",
        &["store a.txt into hot", "store a.txt into cold", "store b.txt into cold", "simulate store c.txt into hot", "simulate store d.txt into hot"],
    );
}

#[test]
fn the_arm_of_a_known_variant_is_the_only_one_listed() {
    let act = "enum Plan { Keep(File), Drop }\nfn act(p: Plan) returns Void {\n    let x: Result<DnaFile, Str> = match p {\n        Keep(f) => store f into hot,\n        Drop => store \"drop.txt\" into hot,\n    }\n}\n";
    lists(&format!("{act}let x: Void = act(Plan::Keep(\"a.txt\"))\n"), &["store a.txt into hot"]);
    // Whether a store works is not known, so both arms are, in order, and what
    // comes after goes on as if it had.
    lists(
        "let r: Result<DnaFile, Str> = store \"a.txt\" into hot\nlet s: DnaFile = kept(r)\nfn kept(r: Result<DnaFile, Str>) returns DnaFile {\n    let f: DnaFile = match r {\n        Ok(f) => twice(f),\n        Err(why) => other(store \"b.txt\" into cold),\n    }\n    store f into cold\n}\nfn twice(f: DnaFile) returns DnaFile {\n    let g: DnaFile = f\n}\nfn other(r: Result<DnaFile, Str>) returns DnaFile {\n    let g: DnaFile = match r {\n        Ok(f) => f,\n        Err(why) => other(store \"c.txt\" into cold),\n    }\n}\n",
        &["store a.txt into hot", "store b.txt into cold", "store c.txt into cold", "store c.txt into cold", "store a.txt into cold"],
    );
}

#[test]
fn a_loop_over_files_lists_those_the_pool_will_have() {
    lists(
        "store \"b.txt\" into hot\nstore \"a/a.txt\" into hot\nstore \"c.txt\" into cold\ndelete \"b.txt\" from hot confirm physical_key\nstore \"d.txt\" into hot\nfor f in files of hot {\n    store f into cold\n    delete f from hot confirm physical_key\n}\nfor f in files of hot {\n    delete f from hot confirm physical_key\n}\n",
        &["store b.txt into hot", "store a/a.txt into hot", "store c.txt into cold", "delete b.txt from hot", "store d.txt into hot", "store a/a.txt into cold", "delete a/a.txt from hot", "store d.txt into cold", "delete d.txt from hot"],
    );
    // Once they hang on whether something worked, the loop is shown once.
    lists(
        "let r: Result<DnaFile, Str> = store \"a.txt\" into hot\nlet s: Result<DnaFile, Str> = match r {\n    Ok(f) => Ok(f),\n    Err(why) => store \"b.txt\" into hot,\n}\nfor f in files of hot {\n    delete f from hot confirm physical_key\n}\n",
        &["store a.txt into hot", "store b.txt into hot", "delete (each file in hot) from hot"],
    );
}

/// Recursion that is sure to happen is followed as far as a run goes, and one
/// that may is followed until it repeats itself. Neither can keep the plan
/// from ending.
#[test]
fn a_plan_ends() {
    let again = "fn again() returns Void {\n    store \"a.txt\" into hot\n    let x: Void = again()\n}\nlet x: Void = again()\n";
    assert_eq!(plan(again).len(), 64);
    let maybe = "fn maybe(r: Result<DnaFile, Str>) returns Result<DnaFile, Str> {\n    let s: Result<DnaFile, Str> = match r {\n        Ok(f) => Ok(f),\n        Err(why) => maybe(store \"b.txt\" into hot),\n    }\n}\nlet r: Result<DnaFile, Str> = maybe(store \"a.txt\" into hot)\n";
    lists(maybe, &["store a.txt into hot", "store b.txt into hot", "store b.txt into hot"]);
    // One that goes on with another variant each time ends by itself.
    let down = "enum N { Two, One, Zero }\nfn down(n: N) returns Result<DnaFile, Str> {\n    let r: Result<DnaFile, Str> = match (store \"a.txt\" into hot) {\n        Ok(f) => Ok(f),\n        Err(why) => match n {\n            Two => down(N::One),\n            One => down(N::Zero),\n            Zero => store \"last.txt\" into cold,\n        },\n    }\n}\nlet r: Result<DnaFile, Str> = down(N::Two)\n";
    lists(down, &["store a.txt into hot", "store a.txt into hot", "store a.txt into hot", "store last.txt into cold"]);
    // Every function calls every other from both arms.
    let web: String = (0..14)
        .map(|i| {
            let calls = |arm: &str| (0..14).filter(|j| j % 2 == usize::from(arm == "Ok")).fold("r".to_string(), |inner, j| if i == j { inner } else { format!("f{j}({inner})") });
            format!("fn f{i}(r: Result<DnaFile, Str>) returns Result<DnaFile, Str> {{\n    let s: Result<DnaFile, Str> = match r {{\n        Ok(f) => {},\n        Err(why) => {},\n    }}\n}}\n", calls("Ok"), calls("Err"))
        })
        .collect();
    let source = format!("{POOLS}{web}let x: Result<DnaFile, Str> = f0(store \"a.txt\" into hot)\n");
    let plan = compile_for_simulation(&source).unwrap();
    assert!(plan.optimiser_notes.iter().any(|note| note.contains("leaves out what comes after")), "{:?}", plan.optimiser_notes);
}
