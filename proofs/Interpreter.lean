import NucleScriptCore

/-!
# An interpreter Lean can run

`Stuck` in `NucleScriptCore` lists the ways a run can fail. A list can miss
one, and then "never stuck" would promise less than it seems to. `interp`
runs a statement and has to answer something for every statement in every
environment: it ended, it is stuck, or it ran out of fuel and was still
running. `interp_means` proves each answer right: ended is an `Eval`, stuck
is a `Stuck`, and still running is a `Run` that has begun as many statements
as there was fuel. A failure missing from the list would leave the
interpreter with a statement it could not answer for, and no proof. That is
completeness for the core's own rules. What a program is given to handle is
no failure in this sense: a store that did not work, or a function that
failed on the way.

A run may take either side of a branch, go round a loop again or leave it,
find that a store or delete worked or not, and fail at any statement. The
interpreter reads these choices from a list. `interp_more_fuel` shows that a list of choices
is one run, which more fuel carries further. `interp_ended_iff`,
`interp_running_iff` and `interp_stuck_iff` show that the choices reach
every `Eval`, every cut `Run` and every `Stuck`, so what holds of the
interpreter for any choices and any fuel holds of every run.
-/

namespace NucleScript

/-! ## The checks a run makes, computed -/

/-- `Conforms`, computed. -/
def conformsB : Ty → Val → Bool
  | .fn _ ts, .closure _ ps _ _ _ => agrees ts ps.types
  | .pool (.prof p), .pool q => decide (p = q)
  | .pool (.var _), .pool _ => true
  | .base b, .base c => decide (b = c)
  | .result t _ rem, .ok v => decide ("Ok" ∈ rem) && conformsB t v
  | .result _ e rem, .err v => decide ("Err" ∈ rem) && conformsB e v
  | .enum e rem, .variant e' tag _ => decide (e = e') && decide (tag ∈ rem)
  | _, _ => false

theorem conformsB_iff (t : Ty) (v : Val) : conformsB t v = true ↔ Conforms t v := by
  fun_induction conformsB t v with
  | case5 t _ rem v ih => simp only [Conforms, Bool.and_eq_true, decide_eq_true_eq, ih]
  | case6 _ e rem v ih => simp only [Conforms, Bool.and_eq_true, decide_eq_true_eq, ih]
  | _ => simp_all [Conforms]

/-- `ArgsConform`, computed. -/
def argsConformB (ρ : Env) : List Ty → List Name → Bool
  | [], [] => true
  | t :: ts, a :: as =>
    match lookup ρ a with
    | some v => conformsB t v && argsConformB ρ ts as
    | none => false
  | _, _ => false

theorem argsConformB_iff (ρ : Env) : ∀ ts as, argsConformB ρ ts as = true ↔ ArgsConform ρ ts as
  | [], [] => ⟨fun _ => .nil, fun _ => rfl⟩
  | [], _ :: _ => ⟨fun h => (by cases h), fun h => (by cases h)⟩
  | _ :: _, [] => ⟨fun h => (by cases h), fun h => (by cases h)⟩
  | t :: ts, a :: as => by
    simp only [argsConformB]
    cases hl : lookup ρ a with
    | none =>
      refine ⟨fun h => (by cases h), fun h => ?_⟩
      cases h with
      | cons hl' _ _ => rw [hl] at hl'; cases hl'
    | some v =>
      simp only [Bool.and_eq_true, conformsB_iff, argsConformB_iff ρ ts as]
      refine ⟨fun h => .cons hl h.1 h.2, fun h => ?_⟩
      cases h with
      | cons hl' hc hr => rw [hl] at hl'; cases hl'; exact ⟨hc, hr⟩

/-- `BindArgs`, computed. -/
def bindArgs (ρ : Env) : Params → List Name → Option Env
  | [], [] => some []
  | (p, t) :: ps, a :: as =>
    match lookup ρ a, bindArgs ρ ps as with
    | some v, some ρf => some ((p, v.underCeiling t.ceiling) :: ρf)
    | _, _ => none
  | _, _ => none

theorem bindArgs_iff (ρ : Env) : ∀ ps as ρf, bindArgs ρ ps as = some ρf ↔ BindArgs ρ ps as ρf
  | [], [], ρf => by
    refine ⟨fun h => ?_, fun h => ?_⟩
    · cases h; exact .nil
    · cases h; rfl
  | [], _ :: _, _ => ⟨fun h => (by cases h), fun h => (by cases h)⟩
  | _ :: _, [], _ => ⟨fun h => (by cases h), fun h => (by cases h)⟩
  | (p, t) :: ps, a :: as, ρf => by
    simp only [bindArgs]
    refine ⟨fun h => ?_, fun h => ?_⟩
    · split at h
      · rename_i v ρr hl hr
        cases h
        exact .cons hl ((bindArgs_iff ρ ps as ρr).mp hr)
      · cases h
    · cases h with
      | cons hl hr =>
        rw [hl, (bindArgs_iff ρ ps as _).mpr hr]

theorem BindArgs.length {ρ ps as ρf} (h : BindArgs ρ ps as ρf) : as.length = ps.length := by
  induction h with
  | nil => rfl
  | cons _ _ ih => simp only [List.length_cons, ih]

theorem ArgsConform.length {ρ ts as} (h : ArgsConform ρ ts as) : as.length = ts.length := by
  induction h with
  | nil => rfl
  | cons _ _ _ ih => simp only [List.length_cons, ih]

theorem agrees_length : ∀ {ts us : List Ty}, agrees ts us = true → ts.length = us.length
  | [], [], _ => rfl
  | [], _ :: _, h => by simp [agrees] at h
  | _ :: _, [], h => by simp [agrees] at h
  | _ :: ts, _ :: us, h => by
    simp only [agrees, Bool.and_eq_true] at h
    simp only [List.length_cons, agrees_length h.2]

theorem Params.types_length (ps : Params) : ps.types.length = ps.length := List.length_map ..

/-- Arguments that have values bind to as many parameters. -/
theorem bindArgs_some {ρ ts as} (h : ArgsConform ρ ts as) :
    ∀ {ps : Params}, as.length = ps.length → ∃ ρf, BindArgs ρ ps as ρf := by
  induction h with
  | nil =>
    intro ps hps
    cases ps with
    | nil => exact ⟨_, .nil⟩
    | cons _ _ => cases hps
  | cons hl _ _ ih =>
    intro ps hps
    cases ps with
    | nil => cases hps
    | cons p ps =>
      obtain ⟨_, hr⟩ := ih (Nat.succ.inj hps)
      exact ⟨_, .cons hl hr⟩

/-- The value a `VExpr` gives, if it has one; `worked` is whether the
operation did. -/
def VExpr.value (P : Program) (ρ : Env) (worked : Bool) : VExpr → Option Val
  | .pool p => some (.pool p)
  | .outcome b => some (if worked then .ok (.base b) else .err (.base "Str"))
  | .lit b => some (.base b)
  | .ok _ _ a => (lookup ρ a).map .ok
  | .err _ _ a => (lookup ρ a).map .err
  | .variant e tag (some a) =>
    match P.payload e tag, lookup ρ a with
    | some t, some v => some (.variant e tag (v.underCeiling t.ceiling))
    | _, _ => none
  | .variant e tag none => (P.payload e tag).map fun _ => .variant e tag (.base "Void")

theorem VExpr.value_evalV {P ρ worked v} {ex : VExpr} (h : ex.value P ρ worked = some v) : EvalV P ρ ex v := by
  cases ex with
  | pool => cases h; exact .pool
  | outcome => cases worked <;> cases h <;> first | exact .outcomeOk | exact .outcomeErr
  | lit => cases h; exact .lit
  | ok t e a =>
    simp only [VExpr.value, Option.map_eq_some_iff] at h
    obtain ⟨_, hl, rfl⟩ := h
    exact .ok hl
  | err t e a =>
    simp only [VExpr.value, Option.map_eq_some_iff] at h
    obtain ⟨_, hl, rfl⟩ := h
    exact .err hl
  | variant e tag a =>
    cases a with
    | some a =>
      simp only [VExpr.value] at h
      split at h
      · rename_i hp hl
        cases h
        exact .variant hp hl
      · cases h
    | none =>
      simp only [VExpr.value, Option.map_eq_some_iff] at h
      obtain ⟨_, hp, rfl⟩ := h
      exact .empty hp

theorem EvalV.value {P ρ ex v} (h : EvalV P ρ ex v) : ∃ worked, ex.value P ρ worked = some v := by
  cases h with
  | pool => exact ⟨true, rfl⟩
  | outcomeOk => exact ⟨true, rfl⟩
  | outcomeErr => exact ⟨false, rfl⟩
  | lit => exact ⟨true, rfl⟩
  | ok hl => exact ⟨true, by rw [VExpr.value, hl]; rfl⟩
  | err hl => exact ⟨true, by rw [VExpr.value, hl]; rfl⟩
  | variant hp hl => exact ⟨true, by rw [VExpr.value, hp, hl]⟩
  | empty hp => exact ⟨true, by rw [VExpr.value, hp]; rfl⟩

/-- Whether there is a value does not depend on whether an operation worked. -/
theorem VExpr.value_none {P ρ worked} {ex : VExpr} (h : ex.value P ρ worked = none) : ∀ v, ¬ EvalV P ρ ex v := by
  intro v hv
  cases hv with
  | pool => cases h
  | outcomeOk => cases h
  | outcomeErr => cases h
  | lit => cases h
  | ok hl => rw [VExpr.value, hl] at h; cases h
  | err hl => rw [VExpr.value, hl] at h; cases h
  | variant hp hl => rw [VExpr.value, hp, hl] at h; cases h
  | empty hp => rw [VExpr.value, hp] at h; cases h

/-! ## The interpreter -/

/-- What running a statement gives, with the events performed: it ended,
`b` as in `Eval`, leaving some fuel and choices unused; it reached something
it cannot do; or the fuel ran out while it was running. -/
inductive Outcome where
  | ended (t : List Event) (b : Bool) (fuel : Nat) (ch : List Bool)
  | stuck (t : List Event)
  | running (t : List Event)

/-- With the events `t` performed before. -/
def Outcome.after (t : List Event) : Outcome → Outcome
  | .ended t' b fuel ch => .ended (t ++ t') b fuel ch
  | .stuck t' => .stuck (t ++ t')
  | .running t' => .running (t ++ t')

/-- What follows a statement runs only if it ended, and not at a `?`, on the
fuel and choices left. -/
def Outcome.andThen (r : Outcome) (next : Nat → List Bool → Outcome) : Outcome :=
  match r with
  | .ended t false fuel ch => (next fuel ch).after t
  | .ended t true fuel ch => .ended t true fuel ch
  | .stuck t => .stuck t
  | .running t => .running t

/-- A call whose body ended returns, at a `?` or not. -/
def Outcome.ofCall : Outcome → Outcome
  | .ended t _ fuel ch => .ended t false fuel ch
  | .stuck t => .stuck t
  | .running t => .running t

mutual
/-- Runs a statement on `fuel`, one unit for each statement it begins,
taking its choices from `ch`. The first one read for a statement is whether
the function fails there: `true` if it does. A list that runs out reads as
`false` from there on, so with no choices left nothing fails. -/
def interp (P : Program) (fuel : Nat) (ch : List Bool) (ρ : Env) (cs : List Ceiling) (s : Stmt) :
    Outcome :=
  match fuel with
  | 0 => .running []
  | n + 1 => if ch.headD false then .ended [] true n ch.tail else proceed P n ch.tail ρ cs s
termination_by 2 * fuel
decreasing_by all_goals omega

/-- Goes on with a statement that did not fail, with `n` units of fuel left
for the ones it runs. The next choice read, by the statements that have one,
is `true` for an operation that failed before it had an effect, for the
first side of a branch, for one more pass of a loop, and for a store or
delete whose value is an `Ok`. (`min left n` is `left`, what the first part
left of its fuel; written so, Lean sees that the fuel goes down.) -/
def proceed (P : Program) (n : Nat) (ch : List Bool) (ρ : Env) (cs : List Ceiling) (s : Stmt) :
    Outcome :=
  match s with
  | .op o =>
    match o.effect, ch.headD false with
    | some e, false => .ended [⟨e, o.confirmed, cs⟩] false n ch.tail
    | _, _ => .ended [] false n ch.tail
  | .stop => .ended [] true n ch
  | .seq s₁ s₂ =>
    (interp P n ch ρ cs s₁).andThen fun left ch => interp P (min left n) ch ρ cs s₂
  | .choice s₁ s₂ =>
    if ch.headD false then interp P n ch.tail ρ cs s₁ else interp P n ch.tail ρ cs s₂
  | .loop body =>
    if ch.headD false then
      (interp P n ch.tail ρ cs body).andThen fun left ch => interp P (min left n) ch ρ cs (.loop body)
    else .ended [] false n ch.tail
  | .letClosure x k ps body rest =>
    interp P n ch ((x, .closure (some x) ps body ρ k.toList) :: ρ) cs rest
  | .letOpaque x k ps body rest =>
    interp P n ch ((x, .closure none ps body ρ k.toList) :: ρ) cs rest
  | .letAlias x k y rest =>
    match lookup ρ y with
    | some v => interp P n ch ((x, v.underCeiling k) :: ρ) cs rest
    | none => .stuck []
  | .callClosure x args ts =>
    match lookup ρ x with
    | some (.closure own ps body ρ' ks) =>
      if agrees ts ps.types then
        if argsConformB ρ ts args then
          match bindArgs ρ ps args with
          | some ρa =>
            (interp P n ch (ρa ++ (selfEnv own (.closure own ps body ρ' ks) ++ ρ')) (ks ++ cs) body).ofCall
          | none => .stuck []
        else .stuck []
      else .stuck []
    | _ => .stuck []
  | .callFun f args _ =>
    match P.fns f with
    | some d =>
      if argsConformB ρ d.params.types args then
        match bindArgs ρ d.params args with
        | some ρf => (interp P n ch ρf cs d.body).ofCall
        | none => .stuck []
      else .stuck []
    | none => .stuck []
  | .letVal x ex rest =>
    match ex.value P ρ (ch.headD false) with
    | some v => interp P n ch.tail ((x, v) :: ρ) cs rest
    | none => .stuck []
  | .tryOk x ty y rest =>
    match lookup ρ y with
    | some (.ok v) => if conformsB ty v then interp P n ch ((x, v.underCeiling ty.ceiling) :: ρ) cs rest else .stuck []
    | some (.err _) => .ended [] true n ch
    | _ => .stuck []
  | .matchTag y tag z s₁ s₂ =>
    match lookup ρ y with
    | some v =>
      match v.tagOf with
      | some (tag', pv) =>
        if tag' = tag then interp P n ch ((z, pv) :: ρ) cs s₁ else interp P n ch ((y, v) :: ρ) cs s₂
      | none => .stuck []
    | none => .stuck []
  | .noMatch _ => .stuck []
termination_by 2 * n + 1
decreasing_by all_goals omega
end

theorem interp_fails {P n ch ρ cs s} :
    interp P (n + 1) (true :: ch) ρ cs s = .ended [] true n ch := by
  rw [interp]
  rfl

theorem interp_proceeds {P n ch ρ cs s} :
    interp P (n + 1) (false :: ch) ρ cs s = proceed P n ch ρ cs s := by
  rw [interp]
  rfl

/-! ## Every answer is right -/

/-- What an outcome claims about running `s` on `n` units of fuel. A run
still going has begun exactly `n` statements, so running out of fuel cannot
hide a failure. -/
def Outcome.Means (P : Program) (ρ : Env) (cs : List Ceiling) (s : Stmt) (n : Nat) : Outcome → Prop
  | .ended t b left _ => ∃ k, n = k + left ∧ Run P ρ cs s k t (.ended b)
  | .stuck t => Stuck P ρ s ∧ ∃ k, k < n ∧ Run P ρ cs s k t .cut
  | .running t => Run P ρ cs s n t .cut

/-- A statement whose run is the run of one other statement. -/
theorem Outcome.Means.step {P ρ cs s ρ' cs' s' n r} (h : Outcome.Means P ρ' cs' s' n r)
    (hrun : ∀ {k t st}, Run P ρ' cs' s' k t st → Run P ρ cs s (k + 1) t st)
    (hstuck : Stuck P ρ' s' → Stuck P ρ s) : Outcome.Means P ρ cs s (n + 1) r := by
  cases r with
  | ended t b left ch =>
    obtain ⟨k, hk, hr⟩ := h
    exact ⟨k + 1, by omega, hrun hr⟩
  | stuck t =>
    obtain ⟨hs, k, hk, hr⟩ := h
    exact ⟨hstuck hs, k + 1, Nat.succ_lt_succ hk, hrun hr⟩
  | running t => exact hrun h

/-- A call. -/
theorem Outcome.Means.call {P ρ cs s ρ' cs' s' n r} (h : Outcome.Means P ρ' cs' s' n r)
    (hrun : ∀ {k t st}, Run P ρ' cs' s' k t st → Run P ρ cs s (k + 1) t st.ofCall)
    (hstuck : Stuck P ρ' s' → Stuck P ρ s) : Outcome.Means P ρ cs s (n + 1) r.ofCall := by
  cases r with
  | ended t b left ch =>
    obtain ⟨k, hk, hr⟩ := h
    exact ⟨k + 1, by omega, hrun hr⟩
  | stuck t =>
    obtain ⟨hs, k, hk, hr⟩ := h
    exact ⟨hstuck hs, k + 1, Nat.succ_lt_succ hk, hrun hr⟩
  | running t => exact hrun h

/-- Two statements in a row: a `seq`, or a loop's body and the loop again. -/
theorem Outcome.Means.andThen {P ρ cs s₁ s₂ s n r next} (h₁ : Outcome.Means P ρ cs s₁ n r)
    (h₂ : ∀ left ch, left ≤ n → Outcome.Means P ρ cs s₂ left (next left ch))
    (hseq : ∀ {k₁ k₂ t₁ t₂ st}, Run P ρ cs s₁ k₁ t₁ (.ended false) → Run P ρ cs s₂ k₂ t₂ st →
      Run P ρ cs s (k₁ + k₂ + 1) (t₁ ++ t₂) st)
    (hstop : ∀ {k t st}, Run P ρ cs s₁ k t st → st ≠ .ended false → Run P ρ cs s (k + 1) t st)
    (hleft : Stuck P ρ s₁ → Stuck P ρ s)
    (hright : ∀ {t}, Eval P ρ cs s₁ t false → Stuck P ρ s₂ → Stuck P ρ s) :
    Outcome.Means P ρ cs s (n + 1) (r.andThen next) := by
  cases r with
  | ended t b left ch =>
    obtain ⟨k, hk, hr⟩ := h₁
    cases b with
    | true => exact ⟨k + 1, by omega, hstop hr (by decide)⟩
    | false =>
      have h := h₂ left ch (by omega)
      simp only [Outcome.andThen]
      cases hn : next left ch with
      | ended t' b' left' ch' =>
        rw [hn] at h
        obtain ⟨k', hk', hr'⟩ := h
        exact ⟨k + k' + 1, by omega, hseq hr hr'⟩
      | stuck t' =>
        rw [hn] at h
        obtain ⟨hs, k', hk', hr'⟩ := h
        exact ⟨hright (hr.eval_of false rfl) hs, k + k' + 1, by omega, hseq hr hr'⟩
      | running t' =>
        rw [hn] at h
        have hn1 : n + 1 = k + left + 1 := by omega
        simp only [Outcome.after, Outcome.Means, hn1]
        exact hseq hr h
  | stuck t =>
    obtain ⟨hs, k, hk, hr⟩ := h₁
    exact ⟨hleft hs, k + 1, Nat.succ_lt_succ hk, hstop hr (by decide)⟩
  | running t => exact hstop h₁ (by decide)

/-- A statement stuck where it stands. -/
theorem Outcome.Means.here {P ρ cs s n} (h : Stuck P ρ s) :
    Outcome.Means P ρ cs s (n + 1) (.stuck []) :=
  ⟨h, 0, Nat.succ_pos _, .cut⟩

/-- Whatever the fuel and the choices, the interpreter's answer is right.
No statement is left out, so `Stuck` misses no way of failing. -/
theorem interp_means (P : Program) : ∀ n ch ρ cs s,
    Outcome.Means P ρ cs s n (interp P n ch ρ cs s) := by
  intro n
  induction n using Nat.strongRecOn with
  | _ n ih =>
  intro ch ρ cs s
  cases n with
  | zero => rw [interp]; exact .cut
  | succ n =>
  have ihn := fun ch ρ cs s => ih n (Nat.lt_succ_self n) ch ρ cs s
  have ihl : ∀ left ch ρ cs s, left ≤ n →
      Outcome.Means P ρ cs s left (interp P (min left n) ch ρ cs s) := by
    intro left ch ρ cs s hl
    rw [Nat.min_eq_left hl]
    exact ih left (Nat.lt_succ_of_le hl) ch ρ cs s
  rw [interp]
  split
  · exact ⟨1, Nat.add_comm n 1, .fail⟩
  generalize ch.tail = ch
  cases s with
  | op o =>
    rw [proceed]
    split
    · rename_i he _
      exact ⟨1, Nat.add_comm n 1, .opEffect he⟩
    · exact ⟨1, Nat.add_comm n 1, .opNothing⟩
  | stop => rw [proceed]; exact ⟨1, Nat.add_comm n 1, .stop⟩
  | seq s₁ s₂ =>
    rw [proceed]
    exact (ihn ch ρ cs s₁).andThen (fun left ch hl => ihl left ch ρ cs s₂ hl) .seq .seqStop
      .seqLeft .seqRight
  | choice s₁ s₂ =>
    rw [proceed]
    split
    · exact (ihn _ ρ cs s₁).step .choiceLeft .choiceLeft
    · exact (ihn _ ρ cs s₂).step .choiceRight .choiceRight
  | loop body =>
    rw [proceed]
    split
    · exact (ihn _ ρ cs body).andThen (fun left ch hl => ihl left ch ρ cs (.loop body) hl)
        .loopStep .loopStop .loopBody .loopAgain
    · exact ⟨1, Nat.add_comm n 1, .loopDone⟩
  | letClosure x k ps body rest =>
    rw [proceed]
    exact (ihn _ _ cs rest).step .letClosure .closureRest
  | letOpaque x k ps body rest =>
    rw [proceed]
    exact (ihn _ _ cs rest).step .letOpaque .opaqueRest
  | letAlias x k y rest =>
    rw [proceed]
    cases hl : lookup ρ y with
    | some v => exact (ihn _ _ cs rest).step (.letAlias hl) (.aliasRest hl)
    | none => exact .here (.aliasUnbound hl)
  | callClosure x args ts =>
    rw [proceed]
    cases hl : lookup ρ x with
    | none => exact .here (.callUnbound hl)
    | some v =>
      cases v with
      | closure own ps body ρ' ks =>
        simp only
        split
        · rename_i hpks
          split
          · rename_i hconf
            have hconf := (argsConformB_iff _ _ _).mp hconf
            cases hb : bindArgs ρ ps args with
            | some ρa =>
              have hbind := (bindArgs_iff _ _ _ _).mp hb
              exact (ihn _ _ _ body).call (.callClosure hl hpks hconf hbind) (.callBody hl hpks hbind)
            | none =>
              -- The types a call must pass are as many as the parameters.
              obtain ⟨ρa, hbind⟩ := bindArgs_some hconf
                (hconf.length.trans ((agrees_length hpks).trans ps.types_length))
              rw [(bindArgs_iff _ _ _ _).mpr hbind] at hb
              cases hb
          · rename_i hconf
            exact .here (.callArgType hl fun h => hconf ((argsConformB_iff _ _ _).mpr h))
        · rename_i hpks
          exact .here (.callType hl (Bool.eq_false_iff.mpr hpks))
      | pool p => exact .here (.callNotClosure hl (fun _ _ _ _ _ h => by cases h))
      | base b => exact .here (.callNotClosure hl (fun _ _ _ _ _ h => by cases h))
      | ok v => exact .here (.callNotClosure hl (fun _ _ _ _ _ h => by cases h))
      | err v => exact .here (.callNotClosure hl (fun _ _ _ _ _ h => by cases h))
      | variant e tag b => exact .here (.callNotClosure hl (fun _ _ _ _ _ h => by cases h))
  | callFun f args inst =>
    rw [proceed]
    cases hf : P.fns f with
    | none => exact .here (.funUnknown hf)
    | some d =>
      simp only
      split
      · rename_i hconf
        have hconf := (argsConformB_iff _ _ _).mp hconf
        cases hb : bindArgs ρ d.params args with
        | some ρf =>
          have hbind := (bindArgs_iff _ _ _ _).mp hb
          exact (ihn _ _ _ d.body).call (.callFun hf hconf hbind) (.funBody hf hbind)
        | none =>
          -- The types a call must pass are as many as the parameters.
          obtain ⟨ρf, hbind⟩ := bindArgs_some hconf (hconf.length.trans d.params.types_length)
          rw [(bindArgs_iff _ _ _ _).mpr hbind] at hb
          cases hb
      · rename_i hconf
        exact .here (.funArgType hf fun h => hconf ((argsConformB_iff _ _ _).mpr h))
  | letVal x ex rest =>
    rw [proceed]
    cases hv : ex.value P ρ (ch.headD false) with
    | some v => exact (ihn _ _ cs rest).step (.letVal (ex.value_evalV hv)) (.valRest (ex.value_evalV hv))
    | none => exact .here (.valNone (ex.value_none hv))
  | tryOk x ty y rest =>
    rw [proceed]
    cases hl : lookup ρ y with
    | none => exact .here (.tryUnbound hl)
    | some v =>
      cases v with
      | ok v =>
        simp only
        split
        · rename_i hc
          exact (ihn _ _ cs rest).step (.tryOk hl ((conformsB_iff _ _).mp hc)) (.tryRest hl)
        · rename_i hc
          exact .here (.tryType hl fun h => hc ((conformsB_iff _ _).mpr h))
      | err v => exact ⟨1, Nat.add_comm n 1, .tryErr hl⟩
      | closure own ps body env ks =>
        exact .here (.tryNotResult hl (fun _ h => by cases h) (fun _ h => by cases h))
      | pool p => exact .here (.tryNotResult hl (fun _ h => by cases h) (fun _ h => by cases h))
      | base b => exact .here (.tryNotResult hl (fun _ h => by cases h) (fun _ h => by cases h))
      | variant e tag b =>
        exact .here (.tryNotResult hl (fun _ h => by cases h) (fun _ h => by cases h))
  | matchTag y tag z s₁ s₂ =>
    rw [proceed]
    cases hl : lookup ρ y with
    | none => exact .here (.matchUnbound hl)
    | some v =>
      simp only
      cases ht : v.tagOf with
      | none => exact .here (.matchNotTagged hl ht)
      | some tp =>
        obtain ⟨tag', pv⟩ := tp
        simp only
        split
        · rename_i heq
          subst heq
          exact (ihn _ _ cs s₁).step (.matchThen hl ht) (.matchThen hl ht)
        · rename_i hne
          exact (ihn _ _ cs s₂).step (.matchElse hl ht hne) (.matchElse hl ht hne)
  | noMatch y => rw [proceed]; exact .here .noMatch

/-! ## The same choices make the same run

`interp_means` finds a `Run` for each answer, but on its own would allow a
different one for each amount of fuel. With the choices fixed, more fuel
only carries the same run further. -/

/-- The events performed, whatever the answer. -/
def Outcome.events : Outcome → List Event
  | .ended t _ _ _ => t
  | .stuck t => t
  | .running t => t

/-- `r'` is what `k` more units of fuel make of `r`: a run that ended or got
stuck gives the same answer, with the extra fuel left over, and one still
running has performed the same events and perhaps more. -/
def Outcome.Extends (k : Nat) (r' : Outcome) : Outcome → Prop
  | .ended t b left ch => r' = .ended t b (left + k) ch
  | .stuck t => r' = .stuck t
  | .running t => ∃ t', r'.events = t ++ t'

theorem Outcome.events_after (t : List Event) (r : Outcome) : (r.after t).events = t ++ r.events := by
  cases r <;> rfl

theorem Outcome.events_ofCall (r : Outcome) : r.ofCall.events = r.events := by
  cases r <;> rfl

theorem Outcome.events_andThen (r : Outcome) (next : Nat → List Bool → Outcome) :
    ∃ t, (r.andThen next).events = r.events ++ t := by
  cases r with
  | ended t b left ch =>
    cases b with
    | true => exact ⟨[], (List.append_nil _).symm⟩
    | false => exact ⟨_, events_after _ _⟩
  | stuck t => exact ⟨[], (List.append_nil _).symm⟩
  | running t => exact ⟨[], (List.append_nil _).symm⟩

theorem Outcome.Extends.after {k r r'} (h : Outcome.Extends k r' r) (t : List Event) :
    Outcome.Extends k (r'.after t) (r.after t) := by
  cases r with
  | ended t₁ b left ch => cases h; rfl
  | stuck t₁ => cases h; rfl
  | running t₁ =>
    obtain ⟨t', h⟩ := h
    exact ⟨t', by rw [events_after, h, List.append_assoc]⟩

theorem Outcome.Extends.ofCall {k r r'} (h : Outcome.Extends k r' r) :
    Outcome.Extends k r'.ofCall r.ofCall := by
  cases r with
  | ended t₁ b left ch => cases h; rfl
  | stuck t₁ => cases h; rfl
  | running t₁ =>
    obtain ⟨t', h⟩ := h
    exact ⟨t', by rw [events_ofCall, h]⟩

theorem Outcome.Extends.andThen {k r r' next next'} (h : Outcome.Extends k r' r)
    (hnext : ∀ left ch, Outcome.Extends k (next' (left + k) ch) (next left ch)) :
    Outcome.Extends k (r'.andThen next') (r.andThen next) := by
  cases r with
  | ended t b left ch =>
    cases h
    cases b with
    | true => rfl
    | false => exact (hnext left ch).after t
  | stuck t => cases h; rfl
  | running t =>
    obtain ⟨t', h⟩ := h
    obtain ⟨u, hu⟩ := events_andThen r' next'
    exact ⟨t' ++ u, by rw [hu, h, List.append_assoc]⟩

/-- Given the same statement and the same choices, more fuel carries the
same run further: what it had performed stays performed, and once it has
ended or got stuck the answer does not change. So each list of choices is
one run, and the fuel is how far along it the interpreter goes. -/
theorem interp_more_fuel (P : Program) : ∀ n k ch ρ cs s,
    Outcome.Extends k (interp P (n + k) ch ρ cs s) (interp P n ch ρ cs s) := by
  intro n
  induction n using Nat.strongRecOn with
  | _ n ih =>
  intro k ch ρ cs s
  cases n with
  | zero => rw [interp.eq_def P 0]; exact ⟨_, rfl⟩
  | succ n =>
  have ihn := fun ch ρ cs s => ih n (Nat.lt_succ_self n) k ch ρ cs s
  have ihl : ∀ left ch ρ cs s, Outcome.Extends k (interp P (min (left + k) (n + k)) ch ρ cs s)
      (interp P (min left n) ch ρ cs s) := by
    intro left ch ρ cs s
    rw [show min (left + k) (n + k) = min left n + k by omega]
    exact ih _ (Nat.lt_succ_of_le (Nat.min_le_right _ _)) k ch ρ cs s
  rw [show n + 1 + k = n + k + 1 by omega]
  have same : ∀ t b ch, Outcome.Extends k (.ended t b (n + k) ch) (.ended t b n ch) :=
    fun _ _ _ => rfl
  have fail : ∀ t, Outcome.Extends k (.stuck t) (.stuck t) := fun _ => rfl
  rw [interp, interp]
  split
  · exact same _ _ _
  generalize ch.tail = ch
  cases s with
  | op o => rw [proceed, proceed]; split <;> exact same _ _ _
  | stop => rw [proceed, proceed]; exact same _ _ _
  | seq s₁ s₂ => rw [proceed, proceed]; exact (ihn _ _ _ _).andThen fun left ch => ihl left ch _ _ _
  | choice s₁ s₂ => rw [proceed, proceed]; split <;> exact ihn _ _ _ _
  | loop body =>
    rw [proceed, proceed]
    split
    · exact (ihn _ _ _ _).andThen fun left ch => ihl left ch _ _ _
    · exact same _ _ _
  | letClosure x c ps body rest => rw [proceed, proceed]; exact ihn _ _ _ _
  | letOpaque x c ps body rest => rw [proceed, proceed]; exact ihn _ _ _ _
  | letAlias x c y rest =>
    rw [proceed, proceed]
    split
    · exact ihn _ _ _ _
    · exact fail _
  | callClosure x args pks =>
    rw [proceed, proceed]
    split
    · split
      · split
        · split
          · exact (ihn _ _ _ _).ofCall
          · exact fail _
        · exact fail _
      · exact fail _
    · exact fail _
  | callFun f args inst =>
    rw [proceed, proceed]
    split
    · split
      · split
        · exact (ihn _ _ _ _).ofCall
        · exact fail _
      · exact fail _
    · exact fail _
  | letVal x ex rest =>
    rw [proceed, proceed]
    split
    · exact ihn _ _ _ _
    · exact fail _
  | tryOk x ty y rest =>
    rw [proceed, proceed]
    split
    · split
      · exact ihn _ _ _ _
      · exact fail _
    · exact same _ _ _
    · exact fail _
  | matchTag y tag z s₁ s₂ =>
    rw [proceed, proceed]
    split
    · split
      · split <;> exact ihn _ _ _ _
      · exact fail _
    · exact fail _
  | noMatch y => rw [proceed, proceed]; exact fail _

/-! ## Every run is reached -/

/-- The outcome of a run standing at `st` after the events `t`, with `left`
units of fuel and the choices `ch` unused. -/
def Status.outcome (t : List Event) (left : Nat) (ch : List Bool) : Status → Outcome
  | .ended b => .ended t b left ch
  | .cut => .running t

/-- For each run there are choices that make the interpreter take it, given
as much fuel as it begins statements, or more if it ended. -/
theorem Run.reached {P ρ cs s n t st} (h : Run P ρ cs s n t st) :
    ∃ ch, ∀ left ch', (st = .cut → left = 0) →
      interp P (n + left) (ch ++ ch') ρ cs s = st.outcome t left ch' := by
  have fuel1 : ∀ left, 1 + left = left + 1 := fun left => Nat.add_comm 1 left
  have fuelS : ∀ n left, n + 1 + left = (n + left) + 1 := by omega
  have fuel2 : ∀ n₁ n₂ left, n₁ + n₂ + 1 + left = (n₁ + (n₂ + left)) + 1 := by omega
  have fuelM : ∀ n₁ n₂ : Nat, min n₂ (n₁ + n₂) = n₂ := by omega
  have call : ∀ (st : Status) t left ch', (st.outcome t left ch').ofCall = st.ofCall.outcome t left ch' := by
    intro st t left ch'
    cases st <;> rfl
  have callCut : ∀ {st : Status} {left : Nat}, (st.ofCall = .cut → left = 0) → st = .cut → left = 0 := by
    intro st left h hst
    subst hst
    exact h rfl
  have after : ∀ (st : Status) t₁ t₂ left ch',
      (st.outcome t₂ left ch').after t₁ = st.outcome (t₁ ++ t₂) left ch' := by
    intro st t₁ t₂ left ch'
    cases st <;> rfl
  have ended : ∀ t left ch' next,
      ((Status.ended false).outcome t left ch').andThen next = (next left ch').after t :=
    fun _ _ _ _ => rfl
  have stopped : ∀ {st : Status} {t left ch' next}, st ≠ .ended false →
      (st.outcome t left ch').andThen next = st.outcome t left ch' := by
    intro st t left ch' next hne
    cases st with
    | cut => rfl
    | ended b =>
      cases b with
      | true => rfl
      | false => exact absurd rfl hne
  induction h with
  | cut =>
    refine ⟨[], fun left ch' hl => ?_⟩
    rw [hl rfl, interp]
    rfl
  | opEffect he =>
    refine ⟨[false, false], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed, he]
    rfl
  | @opNothing _ _ o =>
    refine ⟨[false, true], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed]
    cases o.effect <;> rfl
  | fail =>
    refine ⟨[true], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_fails]
    rfl
  | stop =>
    refine ⟨[false], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed]
    rfl
  | seq _ _ ih₁ ih₂ =>
    obtain ⟨ch₁, h₁⟩ := ih₁
    obtain ⟨ch₂, h₂⟩ := ih₂
    refine ⟨false :: (ch₁ ++ ch₂), fun left ch' hl => ?_⟩
    rw [fuel2, List.cons_append, List.append_assoc, interp_proceeds, proceed, h₁ _ _ (fun h => by cases h), ended, fuelM,
      h₂ _ _ hl, after]
  | seqStop _ hne ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, h _ _ hl, stopped hne]
  | choiceLeft _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: true :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed]
    exact h _ _ hl
  | choiceRight _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed]
    exact h _ _ hl
  | letClosure _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, h _ _ hl]
  | letAlias hy _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hy]
    exact h _ _ hl
  | letOpaque _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, h _ _ hl]
  | callClosure hx hpks hconf hbind _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hx]
    simp only [hpks, (argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    rw [h _ _ (callCut hl), call]
  | callFun hf hconf hbind _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hf]
    simp only [(argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    rw [h _ _ (callCut hl), call]
  | loopDone =>
    refine ⟨[false, false], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed]
    rfl
  | loopStep _ _ ih₁ ih₂ =>
    obtain ⟨ch₁, h₁⟩ := ih₁
    obtain ⟨ch₂, h₂⟩ := ih₂
    refine ⟨false :: true :: (ch₁ ++ ch₂), fun left ch' hl => ?_⟩
    rw [fuel2, List.cons_append, interp_proceeds, proceed]
    simp only [List.cons_append, List.headD_cons, List.tail_cons, ite_true]
    rw [List.append_assoc, h₁ _ _ (fun h => by cases h), ended, fuelM,
      h₂ _ _ hl, after]
  | loopStop _ hne ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: true :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed]
    simp only [List.cons_append, List.headD_cons, List.tail_cons, ite_true]
    rw [h _ _ hl, stopped hne]
  | letVal hv _ ih =>
    obtain ⟨ch, h⟩ := ih
    obtain ⟨worked, hw⟩ := hv.value
    refine ⟨false :: worked :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed]
    simp only [List.cons_append, List.headD_cons, List.tail_cons, hw]
    exact h _ _ hl
  | tryOk hy hc _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hy]
    simp only [(conformsB_iff _ _).mpr hc, ite_true]
    exact h _ _ hl
  | tryErr hy =>
    refine ⟨[false], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed, hy]
    rfl
  | matchThen hy ht _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hy]
    simp only [ht, ite_true]
    exact h _ _ hl
  | matchElse hy ht hne _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hy]
    simp only [ht, hne, ite_false]
    exact h _ _ hl

/-- What a statement does does not depend on the ceilings it runs under;
only the events' record of them does. -/
theorem Eval.under {P ρ cs s t b} (h : Eval P ρ cs s t b) : ∀ cs', ∃ t', Eval P ρ cs' s t' b := by
  induction h with
  | opEffect he => intro cs'; exact ⟨_, .opEffect he⟩
  | opNothing => intro cs'; exact ⟨_, .opNothing⟩
  | fail => intro cs'; exact ⟨_, .fail⟩
  | stop => intro cs'; exact ⟨_, .stop⟩
  | seq _ _ ih₁ ih₂ =>
    intro cs'
    obtain ⟨_, h₁⟩ := ih₁ cs'
    obtain ⟨_, h₂⟩ := ih₂ cs'
    exact ⟨_, .seq h₁ h₂⟩
  | seqStop _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .seqStop h⟩
  | choiceLeft _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .choiceLeft h⟩
  | choiceRight _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .choiceRight h⟩
  | letClosure _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .letClosure h⟩
  | letAlias hl _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .letAlias hl h⟩
  | letOpaque _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .letOpaque h⟩
  | @callClosure _ _ _ _ _ _ _ _ _ ks _ _ _ hl hpks hconf hbind _ ih =>
    intro cs'
    obtain ⟨_, h⟩ := ih (ks ++ cs')
    exact ⟨_, .callClosure hl hpks hconf hbind h⟩
  | callFun hf hconf hbind _ ih =>
    intro cs'
    obtain ⟨_, h⟩ := ih cs'
    exact ⟨_, .callFun hf hconf hbind h⟩
  | loopDone => intro cs'; exact ⟨_, .loopDone⟩
  | loopStep _ _ ih₁ ih₂ =>
    intro cs'
    obtain ⟨_, h₁⟩ := ih₁ cs'
    obtain ⟨_, h₂⟩ := ih₂ cs'
    exact ⟨_, .loopStep h₁ h₂⟩
  | loopStop _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .loopStop h⟩
  | letVal hv _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .letVal hv h⟩
  | tryOk hl hc _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .tryOk hl hc h⟩
  | tryErr hl => intro cs'; exact ⟨_, .tryErr hl⟩
  | matchThen hl ht _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .matchThen hl ht h⟩
  | matchElse hl ht hne _ ih =>
    intro cs'
    obtain ⟨_, h⟩ := ih cs'
    exact ⟨_, .matchElse hl ht hne h⟩

/-- For each way of failing on the list there are choices that make the
interpreter fail. -/
theorem Stuck.reached {P ρ s} (h : Stuck P ρ s) : ∀ cs, ∃ n ch t, interp P n ch ρ cs s = .stuck t := by
  have next : ∀ {ρ cs s₁ s₂ t}, Eval P ρ cs s₁ t false →
      (∀ cs, ∃ n ch t, interp P n ch ρ cs s₂ = .stuck t) → ∀ cs, ∃ n ch t,
        ((interp P n ch ρ cs s₁).andThen fun left ch =>
          interp P (min left n) ch ρ cs s₂) = .stuck t := by
    intro ρ cs₀ s₁ s₂ t h₁ h₂ cs
    obtain ⟨t₁, h₁⟩ := h₁.under cs
    obtain ⟨n₁, h₁⟩ := h₁.run
    obtain ⟨ch₁, h₁⟩ := h₁.reached
    obtain ⟨n₂, ch₂, t₂, h₂⟩ := h₂ cs
    refine ⟨n₁ + n₂, ch₁ ++ ch₂, t₁ ++ t₂, ?_⟩
    rw [h₁ _ _ (fun h => by cases h)]
    simp only [Status.outcome, Outcome.andThen]
    rw [show min n₂ (n₁ + n₂) = n₂ by omega, h₂]
    rfl
  induction h with
  | callUnbound hl => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hl]
  | @callNotClosure _ _ _ _ v hl hnc =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    cases v with
    | closure own ps body ρ' ks => exact absurd rfl (hnc own ps body ρ' ks)
    | _ => rfl
  | callType hl hne =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [hne, Bool.false_eq_true, ite_false]
  | callArgType hl hnc =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only
    split
    · split
      · rename_i hc
        exact absurd ((argsConformB_iff _ _ _).mp hc) hnc
      · rfl
    · rfl
  | @callBody ρ x args ts own ps body ρ' ks ρa hl hpks hbind _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih (ks ++ cs)
    by_cases hc : argsConformB ρ ts args = true
    · refine ⟨n + 1, false :: ch, t, ?_⟩
      rw [interp_proceeds, proceed, hl]
      simp only [hpks, hc, (bindArgs_iff _ _ _ _).mpr hbind, ite_true, h]
      rfl
    · refine ⟨1, [false], [], ?_⟩
      rw [interp_proceeds, proceed, hl]
      simp only [hpks, hc, ite_true, Bool.false_eq_true, ite_false]
  | funUnknown hf => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hf]
  | funArgType hf hnc =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hf]
    simp only
    split
    · rename_i hc
      exact absurd ((argsConformB_iff _ _ _).mp hc) hnc
    · rfl
  | @funBody ρ f args inst d ρf hf hbind _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    by_cases hc : argsConformB ρ d.params.types args = true
    · refine ⟨n + 1, false :: ch, t, ?_⟩
      rw [interp_proceeds, proceed, hf]
      simp only [hc, (bindArgs_iff _ _ _ _).mpr hbind, ite_true, h]
      rfl
    · refine ⟨1, [false], [], ?_⟩
      rw [interp_proceeds, proceed, hf]
      simp only [hc, Bool.false_eq_true, ite_false]
  | aliasUnbound hl => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hl]
  | aliasRest hl _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hl]
    exact h
  | closureRest _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, h]
  | opaqueRest _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, h]
  | @valNone _ _ ex _ hno =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed]
    split
    · rename_i hv
      exact absurd (ex.value_evalV hv) (hno _)
    · rfl
  | valRest hv _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    obtain ⟨worked, hw⟩ := hv.value
    refine ⟨n + 1, false :: worked :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    simp only [List.headD_cons, List.tail_cons, hw]
    exact h
  | tryUnbound hl => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hl]
  | @tryNotResult _ _ _ _ _ v hl hok herr =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    cases v with
    | ok w => exact absurd rfl (hok w)
    | err w => exact absurd rfl (herr w)
    | _ => rfl
  | @tryType _ _ ty _ _ v hl hnc =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only
    split
    · rename_i hc
      exact absurd ((conformsB_iff _ _).mp hc) hnc
    · rfl
  | @tryRest _ _ ty _ _ v hl _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    by_cases hc : conformsB ty v = true
    · refine ⟨n + 1, false :: ch, t, ?_⟩
      rw [interp_proceeds, proceed, hl]
      simp only [hc, ite_true]
      exact h
    · refine ⟨1, [false], [], ?_⟩
      rw [interp_proceeds, proceed, hl]
      simp only [hc, Bool.false_eq_true, ite_false]
  | matchUnbound hl => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hl]
  | matchNotTagged hl ht =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [ht]
  | matchThen hl ht _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [ht, ite_true]
    exact h
  | matchElse hl ht hne _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [ht, hne, ite_false]
    exact h
  | noMatch => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed]
  | seqLeft _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, h]
    rfl
  | seqRight h₁ _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := next h₁ ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    exact h
  | choiceLeft _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: true :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    exact h
  | choiceRight _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    exact h
  | loopBody _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: true :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    simp only [List.headD_cons, List.tail_cons, ite_true, h]
    rfl
  | loopAgain h₁ _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := next h₁ ih cs
    refine ⟨n + 1, false :: true :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    simp only [List.headD_cons, List.tail_cons, ite_true]
    exact h

/-! ## The interpreter and the relations agree -/

/-- The runs the interpreter ends are exactly the `Eval`s. -/
theorem interp_ended_iff {P ρ cs s t b} :
    (∃ n ch left ch', interp P n ch ρ cs s = .ended t b left ch') ↔ Eval P ρ cs s t b := by
  refine ⟨fun ⟨n, ch, left, ch', h⟩ => ?_, fun h => ?_⟩
  · have hm := interp_means P n ch ρ cs s
    rw [h] at hm
    obtain ⟨_, _, hr⟩ := hm
    exact hr.eval_of b rfl
  · obtain ⟨n, hr⟩ := h.run
    obtain ⟨ch, hi⟩ := hr.reached
    exact ⟨_, _, 0, [], hi 0 [] (fun _ => rfl)⟩

/-- The runs it is still in after `n` statements are exactly the runs cut
there. -/
theorem interp_running_iff {P ρ cs s n t} :
    (∃ ch, interp P n ch ρ cs s = .running t) ↔ Run P ρ cs s n t .cut := by
  refine ⟨fun ⟨ch, h⟩ => ?_, fun h => ?_⟩
  · have hm := interp_means P n ch ρ cs s
    rw [h] at hm
    exact hm
  · obtain ⟨ch, hi⟩ := h.reached
    exact ⟨_, hi 0 [] (fun _ => rfl)⟩

/-- It fails exactly where `Stuck` says a run can: the list neither misses
a way of failing nor has one that cannot happen. -/
theorem interp_stuck_iff {P ρ cs s} : (∃ n ch t, interp P n ch ρ cs s = .stuck t) ↔ Stuck P ρ s := by
  refine ⟨fun ⟨n, ch, t, h⟩ => ?_, fun h => h.reached cs⟩
  have hm := interp_means P n ch ρ cs s
  rw [h] at hm
  exact hm.1

/-- A whole shaped program, run from nothing with any choices, whatever fails
in it, has after any number of statements either ended or gone on: it is
never stuck. -/
theorem program_progress {P s} (hP : ShapeOk P) (hs : Shaped P [] s) (n : Nat) (ch : List Bool) :
    (∃ t b left ch', interp P n ch [] [] s = .ended t b left ch' ∧ Eval P [] [] s t b) ∨
    (∃ t, interp P n ch [] [] s = .running t ∧ Run P [] [] s n t .cut) := by
  have hm := interp_means P n ch [] [] s
  cases h : interp P n ch [] [] s with
  | ended t b left ch' =>
    rw [h] at hm
    obtain ⟨_, _, hr⟩ := hm
    exact Or.inl ⟨t, b, left, ch', rfl, hr.eval_of b rfl⟩
  | stuck t => rw [h] at hm; exact absurd hm.1 (program_shapes_sound hP hs)
  | running t => rw [h] at hm; exact Or.inr ⟨t, rfl, hm⟩

end NucleScript
