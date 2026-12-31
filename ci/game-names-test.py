"""Exercise the precheck scanner in a tiny temporary checkout."""

from pathlib import Path
import os
import shutil
import subprocess
import tempfile

root = Path(__file__).resolve().parents[1]
(root / ".scratch").mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=root / ".scratch") as tmp:
    repo = Path(tmp)
    subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
    (repo / "ci").mkdir()
    for ext in ("py", "allow"):
        shutil.copy(root / f"ci/game-names.{ext}", repo / "ci")

    patterns = repo / ".git/test-names"
    patterns.write_text("sampleproject\n")

    def scan():
        return subprocess.run(
            ["python3", "ci/game-names.py"], cwd=repo, text=True, capture_output=True,
            timeout=15, env=dict(os.environ, AMPER_GAME_NAMES=str(patterns)),
        )

    def scan_without_names():
        env = {key: value for key, value in os.environ.items()
               if key != "AMPER_GAME_NAMES"}
        return subprocess.run(
            ["python3", "ci/game-names.py"], cwd=repo, text=True, capture_output=True,
            timeout=15, env=env,
        )

    recipe = Path("crates/amper_vfx/src/recipe.rs")
    (repo / recipe).parent.mkdir(parents=True)
    (repo / recipe).write_text('#[serde(alias = "ultimate")]\n')
    (repo / "notes.md").write_text("handler manager compare wholesale\n")
    result = scan()
    assert result.returncode == 0, result
    (repo / recipe).write_text('const DEFAULT: &str = "ultimate";')
    (repo / "HeroModel.png").write_bytes(b"\0")
    (repo / "config.json").write_text(
        '["manaCost", "Creep", "MinionLane", "Tower", "putt", "golf", "par",'
        '"Tee", "fairway", "hole", "deck", "hand", "mulligan", "roundTimer",'
        '"teamPalette", "fireball", "SampleProject", "projectileTrail", "lockCursorInMatch"]'
    )
    result = scan()
    assert result.returncode == 1, result
    found = {line.split(": ")[1] for line in result.stdout.splitlines()}
    expected = set("ultimate hero mana creep minion lane tower putt golf par tee fairway "
                   "hole deck hand mulligan roundtimer teampalette fireball sampleproject "
                   "projectiletrail lockcursorinmatch".split())
    assert found == expected, found ^ expected

    (repo / recipe).write_text("fn clean() {}\n")
    (repo / "HeroModel.png").unlink()
    (repo / "config.json").write_text("[]\n")
    (repo / "notes.md").write_text("handler manager compare wholesale\n")
    result = scan_without_names()
    assert result.returncode == 0, result
    assert "private names were not checked" in result.stdout.lower(), result.stdout

    (repo / "notes.md").write_text("ultimate\n")
    result = scan_without_names()
    assert result.returncode == 1, result
    assert "ultimate" in result.stdout, result.stdout

    (repo / "notes.md").write_text("handler manager compare wholesale\n")
    (repo / "config.json").write_text('["SampleProject"]\n')
    result = scan_without_names()
    assert result.returncode == 0, result
    assert "sampleproject" not in result.stdout.lower(), result.stdout

    print("Game vocabulary and compatibility checks passed.")
