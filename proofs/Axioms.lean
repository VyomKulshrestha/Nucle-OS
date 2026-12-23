import Lean.Elab.Command
import Checker
import Main

/-! Lists the axioms each main theorem rests on, then checks every
declaration in this folder: none is an axiom, and none rests on one besides
`propext` and `Quot.sound`. CI compares the output with `axioms.expected`,
so a step left unproved (`sorryAx`), a new axiom or a theorem dropped from
the list fails the build. After adding a theorem, write the file again with
`lake env lean Axioms.lean > axioms.expected` and read what changed. -/

open Lean Elab Command in
/-- Reports each axiom declared in this folder, whatever its attributes and
whether or not anything uses it, and each declaration that rests on one it
should not. -/
elab "#check_every_declaration" : command => do
  let env ← getEnv
  let ours := env.header.moduleNames.filter fun m => ![`Init, `Std, `Lean, `Lake].contains m.getRoot
  for f in ← System.FilePath.readDir "." do
    let m := (f.path.fileStem.getD "").toName
    if f.path.extension == some "lean" && m != `Axioms && !ours.contains m then
      logError m!"{f.fileName} is not imported here, so it goes unchecked"
  let source := (← getFileMap).source
  let rest := source.toRawSubstring.extract ((← getRef).getTailPos?.getD 0) source.rawEndPos
  unless rest.trim.isEmpty do logError "what follows this command goes unchecked"
  let here := env.constants.map₂.toList.map Prod.fst
  let imported := env.header.moduleNames.zip env.header.moduleData |>.filter (ours.contains ·.1)
  for c in here ++ (imported.map (·.2.constNames)).flatten.toList do
    let some info := env.find? c | continue
    if info matches .axiomInfo _ then
      logError m!"{c} is an axiom"
      continue
    -- Left out: this command, and the code Lean makes for a `partial`
    -- function, which no theorem can use. Both rest on `Classical.choice`.
    unless here.contains c || info.isPartial || info.isUnsafe do
      for a in ← collectAxioms c do
        unless a == ``propext || a == ``Quot.sound do logError m!"{c} rests on {a}"
  logInfo m!"checked every declaration in {ours.toList}"

#print axioms NucleScript.eval_iff_run
#print axioms NucleScript.Run.of_prefix
#print axioms NucleScript.program_effects_sound
#print axioms NucleScript.program_ceilings_sound
#print axioms NucleScript.program_confirmed
#print axioms NucleScript.program_shapes_sound
#print axioms NucleScript.interp_means
#print axioms NucleScript.interp_more_fuel
#print axioms NucleScript.interp_ended_iff
#print axioms NucleScript.interp_running_iff
#print axioms NucleScript.interp_stuck_iff
#print axioms NucleScript.ends_or_sticks_or_runs
#print axioms NucleScript.program_progress
#print axioms NucleScript.check_sound
#print axioms NucleScript.programOf_covers
#print axioms NucleScript.accept_effects_sound
#print axioms NucleScript.accept_ceilings_sound
#print axioms NucleScript.accept_confirmed
#print axioms NucleScript.accept_shapes_sound
#print axioms NucleScript.accept_progress
#print axioms NucleScript.endless_accepted
#print axioms NucleScript.endless_never_ends
#print axioms NucleScript.endless_deletes

#check_every_declaration
