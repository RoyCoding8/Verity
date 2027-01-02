import Lean
open Lean Elab Term Meta
namespace VerityTrustedCheck
partial def containsIdent (stx : Syntax) (target : Name) : Bool :=
  (stx.isIdent && stx.getId == target) || stx.getArgs.any (fun arg => containsIdent arg target)
partial def findImportStx (stx : Syntax) (target : Name) : Option Syntax :=
  if stx.getKind == `Lean.Parser.Module.import then
    if containsIdent stx target then some stx else none
  else
    stx.getArgs.findSome? (fun arg => findImportStx arg target)
def checkSource (path : String) : TermElabM Unit := do
  let contents <- IO.FS.readFile (System.FilePath.mk path)
  let fileMap := FileMap.ofString contents
  let posOf (stx? : Option Syntax) : Nat × Nat :=
    match stx?.bind (fun s => s.getPos?) with
    | some offset =>
      let pos := fileMap.toPosition offset
      (pos.line, pos.column + 1)
    | none => (1, 1)
  let parsed <- Lean.Parser.testParseFile (<- getEnv) (System.FilePath.mk path)
  let header : Lean.Elab.HeaderSyntax := ⟨parsed[0]⟩
  for dependency in header.imports do
    let module := dependency.module.toString
    unless ["Init", "Lean", "Std"].any (fun root => module == root || module.startsWith (root ++ ".")) do
      let (line, col) := posOf (findImportStx parsed[0] dependency.module)
      throwError "VERITY_PREFLIGHT|unsupported_import|{path}|{line}|{col}|{module}"
  let allowed := ["Lean.Parser.Command.declaration", "Lean.Parser.Command.namespace",
    "Lean.Parser.Command.section",
    "Lean.Parser.Command.end", "Lean.Parser.Command.open", "Lean.Parser.Command.variable",
    "Lean.Parser.Command.universe", "Lean.Parser.Command.moduleDoc", "Lean.Parser.Command.eoi"]
  for command in parsed[1].getArgs do
    unless allowed.contains command.getKind.toString do
      let (line, col) := posOf (some command)
      throwError "VERITY_PREFLIGHT|unsupported_command|{path}|{line}|{col}|{command.getKind}"
def check (name : Name) (statement : Syntax) (allowed : List String) : TermElabM Unit := do
  let actual := (<- getConstInfo name).type
  let expected <- elabType statement
  synthesizeSyntheticMVarsNoPostponing
  let expected <- instantiateMVars expected
  if expected.hasMVar then
    throwError "Lean statement check failed: unresolved metavariable in expected statement"
  unless <- isDefEq actual expected do
    throwError "Lean statement check failed: type mismatch"
  let axioms <- collectAxioms name
  for dependency in axioms do
    let dep := dependency.toString
    if dep == "sorryAx" || (dep.splitOn "._native.").length > 1 || !allowed.contains dep then
      throwError "unauthorized Lean axiom"
  logInfo m!"'{name}' depends on axioms: {axioms.qsort Name.lt |>.map MessageData.ofConstName |>.toList}"
end VerityTrustedCheck
