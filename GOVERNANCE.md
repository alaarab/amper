# Who decides?

The repository owner leads the project, appoints and removes maintainers,
sets release dates and approves publication. Maintainers review changes,
triage reports and enforce the [conduct rules](CODE_OF_CONDUCT.md).
To volunteer, open an issue describing the area and recent contributions.
The lead records appointments and responsibilities in the tracker.

For routine changes, an uninvolved area maintainer checks tests and
compatibility, resolves feedback with the author and records approval.
Escalate disagreements to the lead for a written decision. Anyone with
a conflict steps aside and delegates to an uninvolved maintainer.

## Request for comments (RFC)

1. For a breaking change, new subsystem, format or policy, discuss the
   problem in an issue before implementation.
2. Copy [the template](rfcs/template.md) to `rfcs/<issue>-<topic>.md`.
   Submit it for review and invite affected maintainers and game authors.
3. Allow at least seven days for public comments. Address objections in
   the proposal. Maintainers seek consensus. The lead records acceptance,
   deferral or rejection with reasons in the RFC and issue.
4. Link implementation and migration work to an accepted RFC. Reopen
   discussion if evidence or scope changes. Acceptance sets direction
   and does not promise a release date.
