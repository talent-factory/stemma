# ADR-036: Authentication of agents at the API

**Status:** Accepted

**Amends:** ADR-034

Proposed in STEMMA-423, a design ticket of the map STEMMA-419 (plan phase 6, agent interfaces),
on ADR-034 and the research note `docs/research/agent-interfaces.md` (STEMMA-420).
It answers the second open question of chapter 9, the authentication and the expiry of access
tokens for agents. STEMMA-423 adds a short note to chapter 9; the closing task of the
map carries the decision fully into chapter 9 and creates the slices. It applies ADR-002,
ADR-003, ADR-004, ADR-014 and ADR-024 to the server of ADR-034 and ADR-035. ADR-035 (decision 2)
already moved the key to the start of the server. This ADR amends ADR-034, decision 5, in one
further point: in an enforcing repository a server that is not read-only does not start without
a key (decision 8), where the CLI asks for `--key` only on the commands that sign. ADR-034 notes
the amendment in its history when this ADR is accepted. It also answers the questions that
ADR-035 (decision 4) and ADR-037 (decision 4) hand to STEMMA-423 (decisions 3 and 4 below).

The check at the start (decision 8) was built with STEMMA-480 in `stemma-api`
(`crates/stemma-api/src/agent.rs`). Accepted by the author on 2026-12-29, with STEMMA-487, which
amends decision 8 in one point that a review of STEMMA-480 found: the check read only the public
key, which the register holds for everyone, so a copy of a line of the register started a server
as that identity. The server now proves at its start that it holds the key, by signing a random
nonce as a payload of a kind of its own, `server-start` (`PayloadKind::ServerStart` and
`prove_possession` in `crates/stemma-core/src/signature.rs`). Decision 3 and the alternative "a
signed start of a session" say why this probe is no proof and no signed start of a session.

## Context

ADR-034 puts the server next to a working copy: the client starts it as a subprocess and speaks
MCP to it over stdio, one process per client, bound at its start to one working copy and one
actor, without state between two requests. The actor comes from `--actor` or `STEMMA_ACTOR`.
ADR-035 (decision 2) takes the key from one option of the server at its start, refuses a key on a
hardware token there in phase 6, and offers a read-only mode, `--read-only` (decision 9), with
only the tools that change nothing. ADR-034 leaves open what a token adds for agents,
and where (its consequences name this ticket).

What already holds:

- The actor of the command line is a claim; the text proves nothing about who runs the command
  (ADR-002). The operations whose rule depends on who acts carry a proof, a signature with a key
  that the actor register binds to the acting identity, and the others keep the claim (ADR-003).
  A repository without a register is in open mode, where nothing is checked.
- An agent has a register entry of its own, with its own keys and a role that does not exceed
  the role of its human sponsor, who co-signs the entry. Revoking a key of the sponsor revokes
  every key of their agents from the same log entry; an agent whose sponsorship does not hold can
  have no active key (ADR-004, STEMMA-222, `stemma_core::register`). The fields `model` and
  `session` of an agent are descriptive (ADR-004).
- Towards a hub a key signs a challenge once per command and gets a short-lived token, which
  says only which key speaks, lives only in the memory of the process, shows in no output, and
  is not written to disk. The hub checks the rights of the key on every request against the
  register at the tip of `main`, so a revocation acts on the next request (ADR-024). An agent has
  no account and no token of an identity provider; a time-limited delegation by the sponsor is
  deliberately not built, and the hub issues no keys (ADR-024).
- The threat model is everything that the operating system user reaches, including every key
  file and every `ssh-agent` socket of the user and the token in memory (ADR-003).

The research note reports (sections 3 and 7): the MCP specification makes authorization optional;
a stdio server "SHOULD NOT" follow its authorization part and instead takes its credentials from
the environment; over HTTP it builds on OAuth 2.1 with tokens bound to the server as audience,
and a server must not pass a token through to another service. The hosts use bearer tokens of
one hour to a year or without expiry, and GitLab joins the agent and its human in one token
per run, the composite identity. The note names bearer tokens without expiry as a thing to avoid,
and a mode that looks like a boundary but is none.

## Decision

1. **The local server has no token of its own.** The process of ADR-034 opens no socket, so the
   only caller is the client that started it and holds its standard input and output. A token
   would be a second secret next to the key, kept by the same operating system user and readable
   by the same processes (ADR-003); it would prove nothing that the key does not, and it would
   need a store, a lifetime and a revocation of its own. The server accepts no token from the
   client either, in the arguments of a tool or in its environment.
2. **The credential of an agent is its register key, as for the CLI.** The server takes the key
   at its start, from its option (ADR-035, decision 2), and signs with it as the commands of the
   CLI do with `--key`, from a file or through the `ssh-agent` of the user (ADR-024: one secret
   per actor, for the repository and the hub). The actor stays a
   claim where the CLI takes a claim, and it is proven where the CLI proves it: an operation
   whose rule depends on who acts signs its record with the key, in the same way and with the
   same type of proof as the command (ADR-003, ADR-020). The proof binds the `sponsor` of the
   actor line to the sponsor of the entry, as for every proof (STEMMA-222).
3. **The agent signs records, not calls and not a session.** A call that the CLI would answer
   without a proof gets none from the server, and the server adds no type of proof. A signature
   per call would prove only that the process holds the key, which every process of the user can
   do (ADR-003), and it would be checked by nobody after the call. A signed start of a session
   would turn the descriptive fields `model` and `session` into a claim that looks proven, and it
   would be a bearer of rights for the lifetime of the process. For the call log (STEMMA-424)
   this means: an entry gets no signature of the actor, and the one thing that the server checks
   about the actor beyond the claim is the check at its start (decision 8), which an entry may
   name. Per call the server checks nothing further; the steps that carry a proof check
   themselves. The probe of decision 8, with which the server proves at its start that it holds
   its key, is no type of proof in this sense: its signature is checked once by the server, is
   not stored, and says nothing about `model`, `session`, or a repository.
4. **Scope comes from the binding of the process and from the register, not from a credential.**
   - Repository: the process is bound to one working copy at its start (ADR-034, decision 5). A
     request names no repository, and the server reaches no other local repository; it reaches
     a hub only through the operations of the CLI for that (ADR-034, decision 3).
   - Actor: the process is bound to one actor at its start, by the human or the host that starts
     it. A request names no actor (ADR-034, decision 5), so a model cannot change the actor line
     through a tool, as it could with a shell that sets `STEMMA_ACTOR`.
   - Operations and risk level: the role of the agent's register entry, bounded by the role of
     its sponsor, and the policy of the repository (ADR-003, ADR-004). The core enforces them
     where it enforces them for the CLI: in the steps that carry a proof, such as an approval,
     the gate, or a change of the register. Some operations the core refuses to every agent,
     whatever a tool offers: the purge (ADR-014), the owner override, `--take-over`, `enforce`,
     `remote pin`, and a change of the register entry of another identity (ADR-035, decision 4).
   - A narrower right for one task is a register entry of its own with a lesser role, co-signed
     by the sponsor like any other (ADR-004), not a narrowed token.
   - A list of tools that the MCP adapter offers, or a read-only switch (STEMMA-422), shapes what
     a model sees. It is no boundary: the client can be told to call anything the process can
     do, and the core decides.
   - The commands that the adapter leaves out because they set up trust or agents (ADR-035,
     decision 4: `register`, `init`, `remote add`, `remote remove`, `remote visibility`,
     `op anchor`, `account`, `namespace`, `clone`, `worktree add`) get no rule in the core that
     refuses an agent by its kind. What they change counts only where the register or the hub
     lets it count: a change of the register is level 3 and needs a human owner (ADR-004), which
     an agent never is; a change of the visibility is a statement of a human owner (ADR-024);
     an agent has no account and manages no namespace (ADR-024); and a new working copy or
     clone holds no right that the register does not give. The operations that the core already
     refuses to every agent either cannot be undone (the purge), override the rules of other
     actors (the owner override, `--take-over`, a change of another entry), or switch the trust
     of a repository on in one step (`enforce`, `remote pin`); for these the register would
     come too late to count. The second group has a place where it counts, so a rule by kind
     there would add nothing that the register does not already decide, and like every rule by
     kind it would be advisory as long as the actor is a claim (ADR-014).
5. **No request is judged from a state that the server keeps.** The server keeps no state between
   two requests (ADR-034, decision 6) and caches no answer of the authorizer and no state of a
   key. A request is judged as the same command of the CLI would be judged when it runs: a step
   that needs a proof is checked against the register that the core reads for it, the register
   of the base commit locally (ADR-003) and the register at the tip of `main` on a hub
   (ADR-024). A key that is retired or revoked, or revoked with its sponsor, makes no new proof
   from the next request whose register shows the change; the records that it signed before
   keep the meaning that the register gives them (ADR-003, ADR-026). A revocation that was made
   elsewhere acts locally once it has been fetched and merged into the base commit, and on the
   hub once it lies on the `main` of the hub; the block of a key by the operator bridges the
   time until then (ADR-003, ADR-024). The process is not ended: it holds nothing that a
   revocation must void, and it does not watch the register. An operation that keeps the claim
   locally (ADR-003) still runs for a revoked agent, as it does through the CLI. Stopping the
   process is a matter of the human or the host that started it.
6. **Towards a hub the server keeps a token for one request only.** A request that reaches a hub
   (`fetch`, `push`, and the requests of ADR-030) signs in where the CLI signs in: for a remote
   that asks for a sign-in, or for a request that needs a right (ADR-024; a public repository is
   read without one). It makes one challenge and gets one token, keeps the token in memory, and
   drops it when the request ends. The process keeps no token between two requests. The token
   stays valid at the hub for its lifetime, a setting of the hub (minutes), whether the server
   still holds it or not (ADR-024). The token appears in no result and no message that the
   server returns, and the server passes it to no other service. The hub sees the agent as it
   sees any key: through the register at the tip of `main`, without an account (ADR-024).
7. **No OAuth for the local server.** MCP over stdio takes its credentials from the environment
   of the process rather than from an authorization flow. The local server takes the key from
   its start option, uses the `ssh-agent` socket of the user where the key lies there, and reads
   no credential from any other variable. The sign-in of a hub stays the signed challenge of ADR-024
   and is no OAuth flow. If a later decision gives the API a wire over HTTP (ADR-034, under
   "Alternatives"), that decision answers how a caller authenticates there.
8. **The server checks its binding when it starts, more strictly than the CLI.** In an enforcing
   repository the server reads the register of the base commit of the working copy that it is
   bound to, the register that decision 5 reads for a local step. It refuses to start if the
   actor names no register entry with an active key, or if the `sponsor` of an agent's actor
   line is not the sponsor of its entry. A server that is not read-only also refuses to start
   without a key, or if the key is no active key of that entry; a key on a hardware token it
   refuses in any case (ADR-035, decision 2). A key that the register lists as active binds the
   process only once the server has proven that it holds it (amended by STEMMA-487): it signs a
   random nonce of 32 bytes with the key, as a payload of the kind `server-start`, and checks the
   signature against the public key of the register. A public key alone, such as a copy of the
   line of the register, cannot sign, so the server does not start with it, whether it is
   read-only or not. The signature is not stored, appears in no entry of the call log, and is
   no proof about a repository; the kind of its own keeps it from being taken for any other
   proof, and the nonce makes every probe a new one. The probe is the last check of the start,
   after the owner of the working copy, and it asks for no passphrase, not even on a terminal,
   where a question would block a start that nobody watches: a key with a passphrase must be in
   the `ssh-agent`. The message names the case. The CLI asks for a
   key only on the commands that sign; the server asks at its start because a model cannot
   supply a missing key in the middle of a session, and because a misconfigured host should
   fail before a model has planned on it. A server with `--read-only` (ADR-035, decision 9)
   offers no tool that signs, so it starts without a key, with the actor as a claim, as the
   reading commands of the CLI run; if it is given a key, it checks it as above. The check
   grants nothing: decision 5 applies to every request after the start. In open mode the server
   starts with a claim, as the CLI runs with one, and nothing is proven.

## Threat cases

The model is that of ADR-003. "Covered" means that the decision above stops the case or that an
earlier decision does and this one does not weaken it.

| Case | Covered by | Result |
|---|---|---|
| Another operating system user, or a web page through DNS rebinding, calls the server | ADR-034 (decision 4), decision 1 | No socket and no port; only the parent holds the pipes |
| A token of the server leaks or is replayed | Decision 1 | There is none |
| A token of a hub leaks through a result, a log or the model | Decision 6, ADR-024 | It shows in no output and the server drops its reference after one request, though the memory is not wiped (ADR-024, open item); it says only which key speaks and expires at the hub after minutes |
| The client hands the server a token to use on a hub or elsewhere | Decisions 1 and 6 | The server accepts none and passes none on |
| A model tries to act as another actor through a tool | Decision 4, ADR-034 | A request names no actor; the actor is fixed at the start of the process |
| An agent's process is started with the actor line of a human or another agent | Decisions 2 and 8, ADR-003 | In an enforcing repository the server does not start unless it holds the key of that identity, which it proves by signing a nonce; in open mode a step that takes a claim runs (see below) |
| A server is started with a copy of the public key of another identity, taken from the register | Decision 8 | The copy cannot sign the nonce, so the server does not start in an enforcing repository |
| An agent names a sponsor other than the one of its entry | Decisions 2 and 8, STEMMA-222 | The proof does not count, and the server does not start in an enforcing repository |
| A model is led by its input to exceed its role | Decision 4, ADR-003, ADR-004 | The steps with a proof refuse it, as for the CLI |
| A model is led to purge, while the actor of the process is the agent | Decision 4, ADR-014 | The core refuses an agent before it asks the authorizer |
| A tool list or a read-only switch is taken for a boundary | Decision 4 | It is none, and the design does not rely on it |
| The key of the agent, or of its sponsor, is revoked while the process runs | Decision 5, ADR-024 | No new proof from the next request whose register shows the revocation; the hub refuses once it lies on its `main` |
| The process is pointed at another repository | Decision 4, ADR-034 | A request names none; the binding is fixed at the start |
| A wrong actor, key or sponsor is configured in the host | Decision 8 | The server refuses to start in an enforcing repository |

Cases that stay open, as for the CLI:

- A process of the same operating system user uses the key of the agent, or of its sponsor, and
  is that actor (ADR-003). Agents with keys under one user fall together at levels 0 and 1
  (ADR-004). The protection is a key that is kept apart: an operating system user of its own,
  or a secret of the CI.
- A step that takes a claim runs as whoever the actor line of the process names. In open mode,
  or where the host hands the server the key of a human together with the actor line of that
  human, a process runs such steps as that human, a local purge included, which ADR-014 calls
  advisory until actors are proved. Only the binding at the start, which the human or the host
  sets, keeps a model from it; the real exposure in an enforcing repository is a key of a human
  in the hands of the host of an agent.
- The register of the base commit may differ from the one on `main`: an agent that was added on
  `main` is refused at the start in a working copy whose base commit predates its entry, and a
  revocation on `main` acts there only once it is merged (decisions 5 and 8).
- A revoked agent keeps the steps that take a claim locally until its process is stopped, and a
  revocation that is not yet in the base commit, or not yet on the `main` of the hub, does not
  act there.
- A token of a hub that leaks stays valid at the hub until it expires, and the memory of a
  long-running server is not wiped when it drops the token (ADR-024, open item).
- The fields `model` and `session` stay what the actor line claims.

## Consequences

- An agent has one secret, its key, at the API as at the command line and at the hub. There is
  nothing to issue, to store, to expire or to revoke besides it.
- The server needs no code for authentication of its own apart from the check at its start
  (decision 8): it calls the authorizer and the sign-in that the commands of the CLI call,
  through `stemma-api` (ADR-034).
- An agent's key for the server is a key in a file or an `ssh-agent`, kept apart as ADR-004
  describes: the server refuses a key on a hardware token in phase 6 (ADR-035, decision 2). If
  a later slice lets it announce the touch, every proof and every sign-in would need one,
  because the token of a hub is not kept between requests.
- A read-only server needs no key, so a host that only reads never holds a secret of the agent.
- A request that signs in at a hub costs one sign-in, as one command of the CLI does.
- The answer to "the authentication and expiry of access tokens" in chapter 9 is that the local
  API has no token, and that the server keeps the token of a hub, with the lifetime of ADR-024,
  for one request.

## Alternatives

- **A token that the server issues at its start and every call carries.** Rejected: the caller
  is the parent of the process already, and the token would be a second secret within reach of
  the same user (ADR-003).
- **A token per agent with a scope (repository, operations, highest risk level) and an expiry,
  issued by the sponsor.** Rejected for phase 6: it amounts to the time-limited delegation that
  ADR-024 deliberately does not build, with a clock in a proof and a chain behind the sponsor,
  and the register already bounds an agent by its role. The trigger to revisit: an agent that
  must act for a sponsor for a short time without a register entry of its own.
- **A composite token of the agent and its human per run, as GitLab does.** Rejected: Stemma
  binds the two once in the register through the co-signature (ADR-004), which every reader can
  check without the hub.
- **A signature on every call.** Rejected (decision 3): no reader checks it after the call, and
  every process of the user can make it.
- **A signed start of a session.** Rejected (decision 3): it would look like a proof of `model`
  and `session` and would bear rights for the lifetime of the process. The probe of decision 8
  is not one: it signs a nonce and nothing about the session, it is not stored, and it grants
  nothing.
- **Comparing only the public key at the start.** The first form of decision 8, built in
  STEMMA-480. Replaced by the probe (STEMMA-487): the register holds every public key, so the
  comparison proved nothing, and the line `binding` of the call log looked proven where it was
  not.
- **Keeping the token of a hub for the lifetime of the process.** Rejected for now: it would be
  state between requests (ADR-034, decision 6), and a token that lives longer than one command is
  more to lose. The trigger to revisit: a measured cost of the sign-in per request, or a slice
  that admits a key on a hardware token to the server (ADR-035, decision 2).
- **OAuth 2.1 for the local server.** Rejected: MCP leaves stdio out of its authorization, and the
  server has no audience to protect beyond its parent.

## Open items

- How a caller authenticates if the API gets a wire over HTTP (ADR-034, under "Alternatives").
- What an entry of the call log records of the check at the start (STEMMA-424, ADR-037); per
  decision 3 it carries no signature.
- How the limit per actor counts an agent whose actor is a claim (STEMMA-425).
- Where the session of an agent comes from when a host starts the server (STEMMA-424, ADR-034).
