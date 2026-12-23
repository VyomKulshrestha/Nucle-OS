import Checker

/-! Lists the axioms each theorem rests on. CI compares the output with
`axioms.expected`, so a step left unproved (`sorryAx`), a new axiom or a
theorem dropped from this list fails the build. After adding a theorem,
write the file again with `lake env lean Axioms.lean > axioms.expected` and
read what changed. -/

#print axioms NucleScript.eval_iff_run
#print axioms NucleScript.Run.of_prefix
#print axioms NucleScript.program_effects_sound
#print axioms NucleScript.program_ceilings_sound
#print axioms NucleScript.program_confirmed
#print axioms NucleScript.program_shapes_sound
#print axioms NucleScript.interp_means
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
