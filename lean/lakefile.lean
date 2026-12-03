import Lake
open Lake DSL

package «sanctuary_core» where
  leanOptions := #[⟨`weak.linter.dupNamespace, false⟩]

require aeneas from git
  "https://github.com/AeneasVerif/aeneas.git" @ "b434e6e83413c88a359dd15a2068885ccc4744c2" / "backends/lean"

@[default_target]
lean_lib «SanctuaryCore» where
