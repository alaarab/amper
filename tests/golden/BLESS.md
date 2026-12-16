# Golden bless log

Every change to a reference PNG or a `golden-best.json` under `tests/golden` needs a line here in the same change.
`ci/golden-changes.sh` fails the train otherwise. CI itself never blesses: `amper golden --bless` and
`--allow-missing` are refused when `CI` is set.

| Date | Scenes | Why |
| --- | --- | --- |
