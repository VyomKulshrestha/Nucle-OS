//! `nucle plan` lists what `nucle run` does, in the order it does it.

use nucle_lang::{compile_for_simulation, compile_for_simulation_on, SimulationStep, When};

const POOLS: &str = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }
pool cold: DnaPool { codec: Ternary, redundancy: 4x, profile: Twist }
fn note(s: Str) returns Void { }
";

fn plan(source: &str) -> Vec<String> {
    plan_on(source, None).0
}

/// The steps of a plan, and its notes, for a run on a pool with the files `held`.
fn plan_on(source: &str, held: Option<&[&str]>) -> (Vec<String>, Vec<String>) {
    let source = format!("{POOLS}{source}");
    let held: Option<Vec<String>> = held.map(|held| held.iter().map(ToString::to_string).collect());
    let plan = compile_for_simulation_on(&source, None, held.as_deref()).unwrap_or_else(|e| panic!("{e}\n{source}"));
    let steps = plan.steps
        .iter()
        .filter_map(|step| {
            let does = match step.operation() {
                SimulationStep::Store { file, pool, hardware_free, .. } => format!("{}store {file} into {pool}", if *hardware_free { "simulate " } else { "" }),
                SimulationStep::Delete { file, pool, .. } => format!("delete {file} from {pool}"),
                SimulationStep::Retrieve { pool, .. } => format!("retrieve from {pool}"),
                SimulationStep::ProbabilisticBinding { name, .. } => format!("bind {name}"),
                SimulationStep::Pool { .. } | SimulationStep::When { .. } => return None,
            };
            let conditions: String = step.conditions().iter().map(|when| format!("{when}: ")).collect();
            for when in step.conditions() {
                // The number of the step a condition goes by is that of its text.
                if let When::Operation { step, operation, .. } = when {
                    assert!(plan.steps[*step].operation().to_string().starts_with(operation.as_str()), "{operation}: {}", plan.steps[*step]);
                }
            }
            Some(format!("{conditions}{does}"))
        })
        .collect();
    (steps, plan.optimiser_notes)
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
    // Whether a store works is not known, so both arms are, each with what it
    // hangs on, and so is what comes after and goes by what they give.
    lists(
        "let r: Result<DnaFile, Str> = store \"a.txt\" into hot\nlet s: DnaFile = kept(r)\nfn kept(r: Result<DnaFile, Str>) returns DnaFile {\n    let f: DnaFile = match r {\n        Ok(f) => twice(f),\n        Err(why) => other(store \"b.txt\" into cold),\n    }\n    store f into cold\n}\nfn twice(f: DnaFile) returns DnaFile {\n    let g: DnaFile = f\n}\nfn other(r: Result<DnaFile, Str>) returns DnaFile {\n    let g: DnaFile = match r {\n        Ok(f) => f,\n        Err(why) => other(store \"c.txt\" into cold),\n    }\n}\n",
        &[
            "store a.txt into hot",
            "if `store a.txt into hot` fails: store b.txt into cold",
            "if `store a.txt into hot` fails: if `store b.txt into cold` fails: store c.txt into cold",
            "if `store a.txt into hot` fails: if `store b.txt into cold` fails: if `store c.txt into cold` fails: store c.txt into cold",
            "if `store a.txt into hot` succeeds: store a.txt into cold",
            "if `store a.txt into hot` fails: if `store b.txt into cold` succeeds: store b.txt into cold",
            "if `store a.txt into hot` fails: if `store b.txt into cold` fails: if `store c.txt into cold` succeeds: store c.txt into cold",
            "if `store a.txt into hot` fails: if `store b.txt into cold` fails: if `store c.txt into cold` fails: store f into cold",
        ],
    );
}

/// Both arms were listed as if both ran, where the `match` was on the result
/// itself, and only the `Ok` one where a function had made something else of it.
#[test]
fn both_sides_of_a_store_are_listed_as_alternatives() {
    let (worked, failed) = ("if `store a.txt into hot` succeeds: ", "if `store a.txt into hot` fails: ");
    let onward = "fn keep(f: File, p: Pool<Illumina>) returns Result<DnaFile, Str> {\n    let r: Result<DnaFile, Str> = store f into p\n}\nfn moves(d: DnaFile) returns Void {\n    store d into cold\n    delete d from hot confirm physical_key\n}\nfn again(f: File) returns Void {\n    store f into cold\n}\nfn both(f: File) returns Void {\n    let a: Result<DnaFile, Str> = keep(f, hot)\n    let b: Void = match a {\n        Ok(d) => moves(d),\n        Err(e) => again(f),\n    }\n}\nlet t: Void = both(\"a.txt\")\n";
    lists(onward, &["store a.txt into hot", &format!("{worked}store a.txt into cold"), &format!("{worked}delete a.txt from hot"), &format!("{failed}store a.txt into cold")]);

    // Through an enum, an enum that carries a closure, and a pool.
    let job = "enum Job { Do(Fn() -> Void), Skip }\nfn pick(r: Result<DnaFile, Str>) returns Job {\n    let j: Job = match r {\n        Ok(f) => Job::Do(fn() -> Void { delete \"a.txt\" from hot confirm physical_key }),\n        Err(e) => Job::Skip,\n    }\n}\nfn go(j: Job) returns Void {\n    let t: Void = match j { Do(g) => g(), Skip => keep() }\n}\nfn keep() returns Void {\n    store \"b.txt\" into cold\n}\nlet t: Void = go(pick(store \"a.txt\" into hot))\n";
    lists(job, &["store a.txt into hot", &format!("{worked}delete a.txt from hot"), &format!("{failed}store b.txt into cold")]);
    let into = "pool spare: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\nfn other(r: Result<DnaFile, Str>) returns Void {\n    let p: Pool<Illumina> = match r { Ok(f) => first(), Err(why) => second() }\n    store \"b.txt\" into p\n    pipeline q { encode \"c.txt\" using Ternary, protect with redundancy 4x, store into p }\n    retrieve from p\n}\nfn first() returns Pool<Illumina> {\n    let p: Pool<Illumina> = hot\n}\nfn second() returns Pool<Illumina> {\n    let p: Pool<Illumina> = spare\n}\nlet t: Void = other(store \"a.txt\" into hot)\n";
    lists(
        into,
        &[
            "store a.txt into hot",
            &format!("{worked}store b.txt into hot"),
            &format!("{failed}store b.txt into spare"),
            &format!("{worked}store c.txt into hot"),
            &format!("{failed}store c.txt into spare"),
            &format!("{worked}retrieve from hot"),
            &format!("{failed}retrieve from spare"),
        ],
    );
    // On one side of it, it is known; and what is the same on both hangs on
    // nothing.
    let twice = "fn act(r: Result<DnaFile, Str>) returns Void {\n    let a: Void = match r {\n        Ok(f) => again(r),\n        Err(why) => quiet(),\n    }\n    let file: Str = match r { Ok(f) => \"b.txt\", Err(why) => \"b.txt\" }\n    let c: Void = put(file)\n}\nfn again(r: Result<DnaFile, Str>) returns Void {\n    let a: Void = match r {\n        Ok(f) => note(\"kept\"),\n        Err(why) => put(\"never.txt\"),\n    }\n}\nfn quiet() returns Void { }\nfn put(f: File) returns Void {\n    store f into cold\n}\nlet t: Void = act(store \"a.txt\" into hot)\n";
    lists(twice, &["store a.txt into hot", "store b.txt into cold"]);
    // A call that can fail by any of its `?`, and the case nobody named.
    let call = "fn two() returns Result<DnaFile, Str> {\n    let a: DnaFile = (store \"a.txt\" into hot)?\n    let b: DnaFile = (store \"b.txt\" into hot)?\n}\nfn act(r: Result<DnaFile, Str>) returns Void {\n    let a: Void = match r {\n        Ok(f) => onto(f),\n        _ => put(\"c.txt\"),\n    }\n}\nfn onto(f: DnaFile) returns Void {\n    store f into cold\n}\nfn put(f: File) returns Void {\n    store f into cold\n}\nlet t: Void = act(two())\n";
    lists(call, &["store a.txt into hot", "store b.txt into hot", "if the call of `two` succeeds: store b.txt into cold", "if the call of `two` fails: store c.txt into cold"]);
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
        &["store a.txt into hot", "if `store a.txt into hot` fails: store b.txt into hot", "delete (each file in hot) from hot"],
    );
}

/// Nobody told it what is in the pool, and it said nothing of that.
#[test]
fn a_loop_over_files_goes_over_those_a_pool_has_before() {
    let moves = "store \"b.txt\" into hot\nfor f in files of hot {\n    store f into cold\n    delete f from hot confirm physical_key\n}\n";
    let (steps, notes) = plan_on(moves, Some(&["hot/2025/a.txt", "cold/c.txt", "from another command.txt"]));
    assert_eq!(steps, ["store b.txt into hot", "store 2025/a.txt into cold", "delete 2025/a.txt from hot", "store b.txt into cold", "delete b.txt from hot"]);
    assert!(notes.is_empty(), "{notes:?}");
    let (steps, notes) = plan_on(moves, None);
    assert_eq!(steps, ["store b.txt into hot", "store b.txt into cold", "delete b.txt from hot"]);
    assert!(notes.len() == 1 && notes[0].contains("`for f in files of hot` on line 5"), "{notes:?}");
}

/// `report.txt` can be the end of a longer name, by the rule a run has.
#[test]
fn a_delete_is_listed_as_the_file_it_means() {
    let gone = "delete \"report.txt\" from hot confirm physical_key\n";
    let after = "for f in files of hot {\n    store f into cold\n}\n";
    lists(&format!("store \"2025/report.txt\" into hot\n{gone}{after}"), &["store 2025/report.txt into hot", "delete 2025/report.txt from hot"]);
    lists(&format!("store \"2025/report.txt\" into hot\nstore \"report.txt\" into hot\n{gone}{after}"), &["store 2025/report.txt into hot", "store report.txt into hot", "delete report.txt from hot", "store 2025/report.txt into cold"]);
    let kept = |held: &[&str]| plan_on(&format!("{gone}{after}"), Some(held));
    assert_eq!(kept(&["hot/2025/report.txt", "cold/2024/report.txt"]), (vec!["delete 2025/report.txt from hot".to_string()], vec![]));
    // A run stops at these two.
    for (held, why) in [(&["hot/2025/report.txt", "hot/2024/report.txt"][..], "more than one file"), (&["cold/report.txt"], "has no such file")] {
        let (steps, notes) = kept(held);
        assert_eq!(steps, ["delete report.txt from hot"]);
        assert!(notes[0].contains(why) && notes[1].contains("stops there, on line 4"), "{notes:?}");
    }
    // Nobody read this pool, so it can have one.
    lists(&format!("{gone}{after}"), &["delete report.txt from hot", "store (each file in hot) into cold"]);
}

/// A lab destroys a file, as `explain` says.
#[test]
fn a_delete_is_not_free_of_hardware() {
    let source = format!("{POOLS}store \"a.txt\" into hot\ndelete \"a.txt\" from hot confirm physical_key\nfor f in files of cold {{ delete f from cold confirm physical_key }}\n");
    let steps = compile_for_simulation_on(&source, None, Some(&["cold/b.txt".to_string()])).unwrap().steps;
    let deletes: Vec<&SimulationStep> = steps.iter().filter(|step| matches!(step, SimulationStep::Delete { .. })).collect();
    assert_eq!(deletes.len(), 2);
    for step in deletes {
        assert!(matches!(step, SimulationStep::Delete { hardware_free: false, .. }) && step.to_string().ends_with("hardware_free=false"), "{step}");
    }
}

/// `retain` needs a pool with storage conditions, which only the run could tell
/// of a pool that is a parameter.
#[test]
fn a_store_that_is_sure_to_be_refused_is_not_listed() {
    let keep = "pool shelf: DnaPool { codec: YinYang, redundancy: 4x, profile: Twist, storage: encapsulated at 4C }\nfn keep<P>(p: Pool<P>, f: File) returns Result<DnaFile, Str> {\n    let r: Result<DnaFile, Str> = store f into p { retain: 100y }\n}\n";
    let (steps, notes) = plan_on(&format!("{keep}let one: Result<DnaFile, Str> = keep(shelf, \"a.txt\")\nlet two: Result<DnaFile, Str> = keep(cold, \"b.txt\")\nlet other: Result<DnaFile, Str> = match two {{\n    Ok(f) => store \"never.txt\" into hot,\n    Err(why) => store \"c.txt\" into hot,\n}}\n"), None);
    assert_eq!(steps, ["store a.txt into shelf", "store c.txt into hot"]);
    assert!(notes.len() == 1 && notes[0].contains("`store b.txt into cold` on line 6") && notes[0].contains("retain: 100y"), "{notes:?}");

    // A statement ends the function, and a `?` does, up to a `Result`; if there
    // is none that is the end of the run.
    let puts = |body: &str, returns: &str| format!("fn puts<P>(p: Pool<P>) returns {returns} {{\n    store \"first.txt\" into hot\n    {body}\n    let last: Result<DnaFile, Str> = store \"never.txt\" into hot\n}}\nfn note_it(d: DnaFile, r: Result<DnaFile, Str>) returns Void {{ }}\n");
    for body in ["store \"b.txt\" into p { retain: 9y }", "let d: DnaFile = (store \"b.txt\" into p { retain: 9y })?", "let v: Void = note_it((simulate store \"b.txt\" into p { retain: 9y })?, store \"never.txt\" into cold)"] {
        let caught = format!("{}let r: Result<DnaFile, Str> = puts(cold)\nstore \"after.txt\" into hot\n", puts(body, "Result<DnaFile, Str>"));
        lists(&caught, &["store first.txt into hot", "store after.txt into hot"]);
        if body.contains('?') {
            continue;
        }
        let (steps, notes) = plan_on(&format!("{}let r: Void = puts(cold)\nstore \"never.txt\" into hot\n", puts(body, "Void")), None);
        assert_eq!(steps, ["store first.txt into hot"], "{body}");
        assert!(notes.iter().any(|note| note.contains("the run stops there, on line 10")), "{notes:?}");
    }
    // On one side of something unknown, only that side ends.
    lists(
        "fn puts<P>(p: Pool<P>) returns Result<DnaFile, Str> {\n    store \"b.txt\" into p { retain: 9y }\n    let r: Result<DnaFile, Str> = store \"never.txt\" into hot\n}\nlet a: Result<DnaFile, Str> = store \"a.txt\" into hot\nlet b: Result<DnaFile, Str> = match a {\n    Ok(f) => puts(cold),\n    Err(why) => store \"c.txt\" into hot,\n}\nstore \"after.txt\" into hot\n",
        &["store a.txt into hot", "if `store a.txt into hot` fails: store c.txt into hot", "store after.txt into hot"],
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
    lists(maybe, &["store a.txt into hot", "if `store a.txt into hot` fails: store b.txt into hot", "if `store a.txt into hot` fails: if `store b.txt into hot` fails: store b.txt into hot"]);
    // One that goes on with another variant each time ends by itself.
    let down = "enum N { Two, One, Zero }\nfn down(n: N) returns Result<DnaFile, Str> {\n    let r: Result<DnaFile, Str> = match (store \"a.txt\" into hot) {\n        Ok(f) => Ok(f),\n        Err(why) => match n {\n            Two => down(N::One),\n            One => down(N::Zero),\n            Zero => store \"last.txt\" into cold,\n        },\n    }\n}\nlet r: Result<DnaFile, Str> = down(N::Two)\n";
    let fails = "if `store a.txt into hot` fails: ";
    lists(down, &["store a.txt into hot", &format!("{fails}store a.txt into hot"), &format!("{fails}{fails}store a.txt into hot"), &format!("{fails}{fails}{fails}store last.txt into cold")]);
    // Every function calls every other from both arms.
    let web: String = (0..14)
        .map(|i| {
            let calls = |arm: &str| (0..14).filter(|j| j % 2 == usize::from(arm == "Ok")).fold("r".to_string(), |inner, j| if i == j { inner } else { format!("f{j}({inner})") });
            format!("fn f{i}(r: Result<DnaFile, Str>) returns Result<DnaFile, Str> {{\n    let s: Result<DnaFile, Str> = match r {{\n        Ok(f) => {},\n        Err(why) => {},\n    }}\n}}\n", calls("Ok"), calls("Err"))
        })
        .collect();
    let source = format!("{POOLS}{web}let x: Result<DnaFile, Str> = f0(store \"a.txt\" into hot)\n");
    let plan = compile_for_simulation(&source).unwrap();
    assert!(plan.optimiser_notes.iter().any(|note| note.contains("follows no more than 20000 calls; what it leaves out has no effect")), "{:?}", plan.optimiser_notes);
}

/// The notes of the plan of `source` on what it does not list.
fn left_out(source: &str) -> Vec<String> {
    let notes = compile_for_simulation(&format!("{POOLS}{source}")).unwrap().optimiser_notes;
    notes.into_iter().filter(|note| !note.starts_with("optimiser raised")).collect()
}

const WIPES: &str = "fn quiet() returns Void { }\nfn wipe() returns Void {\n    delete \"a.txt\" from hot confirm physical_key\n}\n";

/// A closure that called a function of its own name from an arm was taken for
/// one that calls itself, and what the function did was left out.
#[test]
fn a_function_with_the_name_of_the_closure_that_calls_it_is_followed() {
    let source = format!("{WIPES}let wipe: Fn() -> Void = fn() -> Void {{\n    let x: Void = match (store \"a.txt\" into hot) {{\n        Ok(wipe) => wipe(),\n        Err(why) => quiet(),\n    }}\n}}\nlet x: Void = wipe()\n");
    lists(&source, &["store a.txt into hot", "if `store a.txt into hot` succeeds: delete a.txt from hot"]);
    assert!(left_out(&source).is_empty(), "{:?}", left_out(&source));
}

/// Closures from one literal were taken for the same one, whatever each had
/// captured.
#[test]
fn closures_from_one_literal_are_told_apart_by_what_they_captured() {
    // One calls the other from an arm.
    let source = format!("{WIPES}fn tries(k: Fn() -> Void) returns Fn() -> Void {{\n    let c: Fn() -> Void = fn() -> Void {{\n        let x: Void = match (store \"b.txt\" into hot) {{\n            Ok(f) => k(),\n            Err(why) => quiet(),\n        }}\n    }}\n}}\nlet c: Fn() -> Void = fn() -> Void {{\n    let x: Void = wipe()\n}}\nlet one: Fn() -> Void = tries(c)\nlet two: Fn() -> Void = tries(one)\nlet k: Fn() -> Void = tries(two)\nlet x: Void = k()\n");
    let works = "if `store b.txt into hot` succeeds: ";
    lists(&source, &["store b.txt into hot", &format!("{works}store b.txt into hot"), &format!("{works}{works}store b.txt into hot"), &format!("{works}{works}{works}delete a.txt from hot")]);
    assert!(left_out(&source).is_empty(), "{:?}", left_out(&source));
    // A store decides which of two is called.
    let source = format!("{WIPES}fn wraps(k: Fn() -> Void) returns Fn() -> Void {{\n    let c: Fn() -> Void = fn() -> Void {{\n        let x: Void = k()\n    }}\n}}\nlet none: Fn() -> Void = fn() -> Void {{ }}\nlet wipes: Fn() -> Void = fn() -> Void {{\n    let x: Void = wipe()\n}}\nlet one: Fn() -> Void = wraps(none)\nlet two: Fn() -> Void = wraps(wipes)\nlet c: Fn() -> Void = match (store \"a.txt\" into hot) {{\n    Ok(f) => one,\n    Err(why) => two,\n}}\nlet x: Void = c()\n");
    lists(&source, &["store a.txt into hot", "if `store a.txt into hot` fails: delete a.txt from hot"]);
}

/// Whatever a plan does not list, a note says what kind of thing it may be, as
/// the checker has it for the call.
#[test]
fn a_note_names_the_effects_of_what_is_left_out() {
    let repeats = |also: &str| format!("fn maybe(r: Result<DnaFile, Str>) returns Result<DnaFile, Str> {{\n{also}    let s: Result<DnaFile, Str> = match r {{\n        Ok(f) => Ok(f),\n        Err(why) => maybe(store \"b.txt\" into hot),\n    }}\n}}\nlet r: Result<DnaFile, Str> = maybe(store \"a.txt\" into hot)\n");
    let shown = "the plan shows a call of 'maybe' that can repeat itself only once";
    assert_eq!(left_out(&repeats("")), [format!("{shown}; what it leaves out may store")]);
    assert_eq!(left_out(&repeats("    let gone: Result<Void, Str> = delete \"c.txt\" from hot confirm physical_key\n")), [format!("{shown}; what it leaves out may delete and store")]);
    // More closures than the plan tells apart: it said nothing.
    let choices: String = (1..70).map(|i| format!("let k{i}: Fn() -> Void = match (store \"{i}.txt\" into hot) {{\n    Ok(f) => stores{i}(),\n    Err(why) => k{},\n}}\n", i - 1)).collect();
    let makers: String = (1..70).map(|i| format!("fn stores{i}() returns Fn() -> Void {{\n    let c: Fn() -> Void = fn() -> Void {{\n        store \"{i}.txt\" into cold\n    }}\n}}\n")).collect();
    let source = format!("{WIPES}{makers}let k0: Fn() -> Void = fn() -> Void {{\n    let x: Void = wipe()\n}}\n{choices}let x: Void = k69()\n");
    assert_eq!(left_out(&source), ["the plan cannot tell what a call of 'k69' runs; what it leaves out may delete and store"]);
    // An `Err` holds a message, so a call by its name is of the function.
    let source = format!("{WIPES}let x: Void = match (store \"a.txt\" into hot) {{\n    Ok(f) => quiet(),\n    Err(wipe) => wipe(),\n}}\n");
    lists(&source, &["store a.txt into hot", "if `store a.txt into hot` fails: delete a.txt from hot"]);
    assert!(left_out(&source).is_empty(), "{:?}", left_out(&source));
}

/// A note names a delete where one of the closures left out has one, and not
/// because the checker cannot see into what a call gives. The function `wipe`
/// is there in each program, and no closure calls it unless `first` says so.
#[test]
fn a_note_goes_by_the_closures_that_are_left_out() {
    let program = |first: &str, last: &str, call: &str| {
        let more: String = (1..70)
            .map(|i| format!("fn mk{i}() returns Fn() -> Void {{ let c: Fn() -> Void = fn() -> Void {{ store \"b.txt\" into cold {{ coverage: {}x }} }} }}\nlet k{i}: Fn() -> Void = match (store \"b.txt\" into cold) {{ Ok(f) => mk{i}(), Err(e) => idc(k{}) }}\n", i + 3, i - 1))
            .collect();
        format!(
            "{WIPES}fn idc(k: Fn() -> Void) returns Fn() -> Void {{ let c: Fn() -> Void = k }}\nfn wraps(k: Fn() -> Void) returns Fn() -> Void {{ let c: Fn() -> Void = fn() -> Void {{ let x: Void = k() }} }}\n\
             let k0: Fn() -> Void = {first}\nlet wipes: Fn() -> Void = fn() -> Void {{ let x: Void = wipe() }}\n{more}\
             fn mk70() returns Fn() -> Void {{ let c: Fn() -> Void = {last} }}\nlet k70: Fn() -> Void = match (store \"b.txt\" into cold) {{ Ok(f) => mk70(), Err(e) => idc(k69) }}\n{call}"
        )
    };
    let stores = "fn() -> Void { store \"b.txt\" into cold }";
    let deletes = "fn() -> Void { delete \"a.txt\" from hot confirm physical_key }";
    // The last one is followed, so what it does has lines of its own.
    let call = "let x: Void = k70()\n";
    for (last, lines) in [(stores, 0), (deletes, 1)] {
        assert_eq!(left_out(&program(stores, last, call)), ["the plan cannot tell what a call of 'k70' runs; what it leaves out may store"]);
        assert_eq!(plan(&program(stores, last, call)).iter().filter(|line| line.contains("delete a.txt from hot")).count(), lines);
    }
    let note = |name: &str, may: &str| vec![format!("the plan cannot tell what a call of '{name}' runs; what it leaves out may {may}")];
    for (first, may) in [(stores, "store"), (deletes, "delete and store"), ("fn() -> Void { let x: Void = wipe() }", "delete and store")] {
        assert_eq!(left_out(&program(first, stores, call)), note("k70", may));
        // Through what captured it, passed on, out of a `Result` and an enum.
        for (call, name) in [
            ("let w: Fn() -> Void = wraps(k70)\nlet x: Void = w()\n", "k"),
            ("fn runs(a: Fn() -> Void) returns Void { let x: Void = a() }\nlet x: Void = runs(k70)\n", "a"),
            ("fn runs(a: Fn() -> Void) returns Result<Str, Str> {\n    let r: Result<Fn() -> Void, Str> = Ok(a)\n    let b: Fn() -> Void = r?\n    let x: Void = b()\n    let done: Result<Str, Str> = Ok(\"x\")\n}\nlet x: Result<Str, Str> = runs(k70)\n", "b"),
            ("enum T { Run(Fn() -> Void), Idle }\nlet t: T = T::Run(k70)\nlet x: Void = match t { Run(step) => step(), Idle => quiet() }\n", "step"),
        ] {
            assert_eq!(left_out(&program(first, stores, call)), note(name, may), "{call}");
        }
    }
    // One among those left out that only calls what it captured.
    let wrapped = |captured: &str| program(stores, stores, call).replace("Err(e) => idc(k0)", &format!("Err(e) => wraps({captured})"));
    assert_eq!(left_out(&wrapped("k0")), note("k70", "store"));
    assert_eq!(left_out(&wrapped("wipes")), note("k70", "delete and store"));
    // What an enum's name means where a closure was written is not known where
    // it is called, so the note goes by the whole declaration there.
    let own = "fn runs(a: Fn() -> Void) returns Void {\n    enum Own { Run(Fn() -> Void) }\n    let x: Void = a()\n}\nlet x: Void = runs(k70)\n";
    assert_eq!(left_out(&program(stores, stores, own)), note("a", "delete, store and sequence"));
}

/// A call that can repeat itself does what it did before, whatever else is in
/// the declaration it comes from.
#[test]
fn a_note_on_a_repeated_call_goes_by_that_call() {
    let source = format!("{WIPES}fn maybe(r: Result<DnaFile, Str>, then: Fn() -> Void) returns Result<DnaFile, Str> {{\n    let x: Void = then()\n    let s: Result<DnaFile, Str> = match r {{\n        Ok(f) => Ok(f),\n        Err(why) => maybe(store \"b.txt\" into hot, then),\n    }}\n}}\nfn both() returns Void {{\n    let x: Void = wipe()\n    let r: Result<DnaFile, Str> = maybe(store \"a.txt\" into hot, THEN)\n}}\nlet x: Void = both()\n");
    let shown = "the plan shows a call of 'maybe' that can repeat itself only once; what it leaves out may";
    assert_eq!(left_out(&source.replace("THEN", "fn() -> Void { }")), [format!("{shown} store")]);
    assert_eq!(left_out(&source.replace("THEN", "fn() -> Void { let x: Void = wipe() }")), [format!("{shown} delete and store")]);
}

/// A function can have as many steps as loops write out, and be called as often.
#[test]
fn a_plan_stops_following_calls_after_so_many_steps() {
    let list = |n: usize| (0..n).map(|k| format!("\"f{k}\"")).collect::<Vec<_>>().join(", ");
    let source = format!("fn many() returns Void {{\n    for v in [{}] {{\n        store v into hot\n    }}\n}}\nfor w in [{}] {{\n    let x: Void = many()\n}}\n", list(20_000), list(400));
    assert_eq!(left_out(&source), ["the plan follows no calls after 250000 steps; what it leaves out may store"]);
    assert!(plan(&source).len() < 280_000);
}

/// A variant called `Err` was taken for a `Result` that is one, where a
/// function gives back what a `?` left.
#[test]
fn a_variant_called_err_is_no_failed_result() {
    let source = format!("{WIPES}enum E {{ Ok(Str), Err(Str) }}\nfn f(r: Result<E, Str>) returns Result<E, Str> {{ let e: E = r? }}\nlet x: Result<E, Str> = f(Ok(E::Err(\"no\")))\nlet t: Void = match x {{ Ok(e) => wipe(), Err(w) => quiet() }}\n");
    lists(&source, &["if the call of `f` succeeds: delete a.txt from hot"]);
}

/// A store that says nothing of coverage was shown with its redundancy as one.
#[test]
fn a_store_shows_the_coverage_it_has() {
    let source = "store \"a.txt\" into hot\nstore \"b.txt\" into hot { coverage: 9x }\nsimulate store \"c.txt\" into hot\nsimulate store \"d.txt\" into hot { coverage: 1000x }\n";
    let plan = compile_for_simulation(&format!("{POOLS}{source}")).unwrap();
    let coverage: Vec<Option<usize>> = plan.steps.iter().filter_map(|step| if let SimulationStep::Store { coverage, .. } = step { Some(*coverage) } else { None }).collect();
    assert_eq!(coverage, [None, Some(9), Some(4), Some(300)]);
    let text = plan.to_string();
    assert!(text.contains("store a.txt into hot redundancy=4x profile=Illumina") && text.contains("store b.txt into hot redundancy=4x coverage=9x profile=Illumina"), "{text}");
}

/// An `import` in an `if` brings nothing in, and `plan` and the report of effects
/// took it for one that does: for the program's own function of the name they
/// had the package's, which deletes nothing.
#[test]
fn an_import_in_an_if_does_not_hide_a_function() {
    let own = "fn archive_with_guarantee(data: File, target: Pool<Illumina>, guarantee: Recovery) returns Void {\n    delete data from target confirm physical_key\n}\n";
    let import = "import { archive_with_guarantee } from \"nuclescript/presets\"";
    for block in [format!("if 1 < 2 {{ {import} }}\n"), format!("if 1 > 2 {{ }} else {{ {import} }}\n"), format!("for x in [\"a\"] {{ {import} }}\n")] {
        for program in [format!("{own}{block}"), format!("{block}{own}")] {
            let source = format!("{POOLS}store \"a.txt\" into hot\n{program}let noisy: Pool<Illumina, 0.35%> = simulate hot under Illumina\nlet rec: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)\nlet y: Void = archive_with_guarantee(\"a.txt\", hot, rec)\n");
            let steps = compile_for_simulation(&source).unwrap_or_else(|e| panic!("{e}")).steps;
            assert_eq!(steps.iter().filter(|step| matches!(step, SimulationStep::Delete { file, pool, .. } if file == "a.txt" && pool == "hot")).count(), 1, "{steps:?}\n{source}");
            let checked = nucle_lang::compile(&source).unwrap().program;
            assert_eq!(nucle_lang::effects::effect_summary(&checked).declarations.last().unwrap().effect, nucle_lang::Effect::Destructive, "{source}");
        }
    }
}

/// What a `Void` function ends on is lost, and the plan took it for what the
/// call gives.
#[test]
fn a_void_function_gives_nothing_back() {
    let quiet = "fn quiet() returns Void { }\nfn takes(quiet: Void) returns Void { let t: Void = quiet() }\n";
    let ends = "let k: Fn() -> Void = fn() -> Void { delete \"a.txt\" from hot confirm physical_key }";
    for f in [format!("fn f() returns Void {{ {ends} }}\n"), format!("let f: Fn() -> Void = fn() -> Void {{ {ends} }}\n")] {
        let plan = compile_for_simulation(&format!("{POOLS}{quiet}{f}let v: Void = f()\nlet x: Void = takes(v)\n")).unwrap();
        assert!(!plan.steps.iter().any(|step| matches!(step.operation(), SimulationStep::Delete { .. })), "{:?}", plan.steps);
    }
}
