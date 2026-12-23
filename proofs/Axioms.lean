import Checker

/-! Lists the axioms each theorem rests on. CI fails if `sorryAx` appears,
which would mean a step was left unproved. -/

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
