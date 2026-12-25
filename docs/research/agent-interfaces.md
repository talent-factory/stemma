# How version control systems and code hosts expose their operations to agents

Research note for STEMMA-420, part of the map STEMMA-419 (plan phase 6, agent interfaces). It
collects what the MCP servers and agent interfaces of GitHub, GitLab, Git and Jujutsu offer, and
what the Model Context Protocol itself requires, along five lines: the granularity of the tools,
the transport, authentication and the lifetime of tokens, what a call log records, and rate
limits. It feeds the open questions of chapter 9 (`docs/chapters/09-phase6-agent-interfaces.tex`)
on the selection of tools, authentication and tokens, and parallel agents. It does not cover
the fourth question, commits and merges on the hub for agents without a clone (ADR-015), nor
the API server on the core that the scope of the chapter names.
It records facts and decides nothing for Stemma; section 7 lists what the design tickets of
STEMMA-419 may take over or may want to avoid, as questions for them.

## Sources and method

Sources are primary: the specification, the documentation, and the source code of the projects
that own the behaviour. All pages were read on 2026-12-25 from the default branch or the current
revision, not pinned to a commit, so details can move. The pages were read through a fetch tool
that hands back a summary written by a model. Text in quotation marks is the wording as it was
handed back; it was not compared character by character with the live page. Numbers in this note
should be checked against the page before a design ticket relies on one. Claims marked
**unverified** could not be confirmed in a primary source.

Each claim names its source in square brackets.

- `[mcp-tools]` <https://modelcontextprotocol.io/specification/2026-07-28/server/tools>
- `[mcp-schema]` <https://modelcontextprotocol.io/specification/2026-07-28/schema>
  (section `ToolAnnotations`)
- `[mcp-stdio]`, `[mcp-http]` the pages `basic/transports/stdio` and
  `basic/transports/streamable-http` under
  <https://modelcontextprotocol.io/specification/2026-07-28/>
- `[mcp-auth]` <https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization>
  and its page `security-considerations`
- `[mcp-sec]` the page `basic/security_best_practices` under
  <https://modelcontextprotocol.io/specification/2026-07-28/>
- `[mcp-ver]` <https://modelcontextprotocol.io/specification/versioning>
- `[mcp-git]` `src/git/README.md` in <https://github.com/modelcontextprotocol/servers>
- `[gh-readme]` `README.md` in <https://github.com/github/github-mcp-server>
- `[gh-docs]` `docs/remote-server.md`, `docs/server-configuration.md`, `docs/scope-filtering.md`,
  `docs/streamable-http.md`, `docs/feature-flags.md` in the same repository
- `[gh-src]` `cmd/github-mcp-server/main.go` and `pkg/github/pullrequests.go` in the same
  repository
- `[gh-app-token]`, `[gh-user-token]` the pages
  `generating-an-installation-access-token-for-a-github-app` and `refreshing-user-access-tokens`
  under <https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/>
- `[gh-pat]` the page `managing-your-personal-access-tokens` under
  <https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/>
- `[gh-audit-token]` the page `identifying-audit-log-events-performed-by-an-access-token` under
  <https://docs.github.com/en/organizations/keeping-your-organization-secure/>, in
  `managing-security-settings-for-your-organization/`
- `[gh-audit-ent]` the page `audit-log-events-for-your-enterprise` under
  <https://docs.github.com/en/enterprise-cloud@latest/admin/monitoring-activity-in-your-enterprise/>
  in `reviewing-audit-logs-for-your-enterprise/`
- `[gh-copilot]` <https://docs.github.com/en/copilot/responsible-use/copilot-coding-agent>,
  <https://docs.github.com/en/copilot/concepts/agents/coding-agent/about-coding-agent>, and the
  page `track-copilot-sessions` under
  <https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent/>
- `[gh-rate]` <https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api>
- `[gl-mcp]` <https://docs.gitlab.com/user/model_context_protocol/mcp_server/>
- `[gl-tools]` <https://docs.gitlab.com/user/model_context_protocol/mcp_server_tools/>
- `[gl-oauth]` <https://docs.gitlab.com/integration/oauth_provider/>
- `[gl-pat]` <https://docs.gitlab.com/user/profile/personal_access_tokens/>
- `[gl-prat]` <https://docs.gitlab.com/user/project/settings/project_access_tokens/>
- `[gl-sa]` <https://docs.gitlab.com/user/profile/service_accounts/>
- `[gl-ci]` <https://docs.gitlab.com/user/duo_agent_platform/composite_identity/>
- `[gl-audit]` <https://docs.gitlab.com/api/audit_events/> and
  <https://docs.gitlab.com/user/compliance/audit_events/>
- `[gl-rate]` <https://docs.gitlab.com/user/gitlab_com/rate_limits/>
- `[jj-oplog]` <https://docs.jj-vcs.dev/latest/operation-log/>
- `[jj-proto]` `simple-stores/src/protos/simple_op_store.proto` and `lib/src/transaction.rs` in
  <https://github.com/jj-vcs/jj>
- `[jj-config]` <https://docs.jj-vcs.dev/latest/config/>
- `[jj-tmpl]` <https://docs.jj-vcs.dev/latest/templates/>
- `[jj-cli]` <https://docs.jj-vcs.dev/latest/cli-reference/>
- `[jj-conc]` <https://docs.jj-vcs.dev/latest/technical/concurrency/>
- `[jj-dec]`, `[jj-tools]` `docs/project-decisions.md` and `docs/community_tools.md` in
  <https://github.com/jj-vcs/jj>
- `[git]` <https://git-scm.com/docs/git>
- `[git-status]` <https://git-scm.com/docs/git-status>
- `[git-trailers]` <https://git-scm.com/docs/git-interpret-trailers>
- `[git-update-ref]` <https://git-scm.com/docs/git-update-ref> (section "Logging updates")
- `[gh-coauthor]` the page `creating-a-commit-with-multiple-authors` under
  <https://docs.github.com/en/pull-requests/how-tos/commit-changes/>
- `[cc-attr]` <https://code.claude.com/docs/en/settings-reference#attribution>

The documentation of Jujutsu moved from `jj-vcs.github.io/jj` to `docs.jj-vcs.dev`; the old
address redirects.

## Summary

- **Granularity.** Neither host offers one tool per command or one coarse tool per task. GitHub
  bundles the reads of one object into one tool with a `method` argument (`issue_read`,
  `pull_request_read`) and keeps writes close to one endpoint (`create_pull_request`,
  `merge_pull_request`). GitLab lists 82 tools, one per domain operation, with `save_*`
  tools that create or update. Both group tools into toolsets that a client switches on, and
  both have a read-only mode. The reference Git server of MCP has one tool per Git command.
- **Transport.** Both hosts run a hosted server over Streamable HTTP and document a local stdio
  process per client (GitHub its own binary, GitLab a proxy, `mcp-remote`). The MCP revision
  2026-07-28 removed sessions from the protocol; state that a server needs travels as an
  explicit handle in the arguments.
- **Authentication.** Authorization is optional in the specification. If an HTTP server uses
  it, it builds on OAuth 2.1 with tokens bound to the server as audience, and passing a token
  through is forbidden; stdio takes its credentials from the environment. Lifetimes of tokens
  that agents use: one hour (GitHub App installation), two hours (GitLab OAuth), eight hours
  (GitHub user token), up to 365 days or without limit (personal tokens).
  GitLab binds an agent to the human who started it in one token, the composite identity.
- **Call logs.** No host has an audit event of its own for an MCP call: a call is an API request
  of the token. GitHub records a hash of the token and the kind of access; GitLab records the
  method and path of every REST request made with the token scope of its agents. The local
  GitHub server can log tool name, duration and outcome, never arguments. No external log
  records a model version. Jujutsu's operation log records user, host, time, and free
  attributes per operation.
- **Rate limits.** The hosts limit mostly per user, with further units per app installation and
  per repository at GitHub. GitLab has a separate, lower limit for its MCP endpoint (60 or 600
  requests per minute by plan), counted per user, not per client or token. GitHub documents no
  MCP limit of its own. The MCP specification requires servers to rate-limit tool calls.

## 1. Granularity of the tools

### 1.1 The protocol

A tool has a `name`, an optional `title` and `description`, an `inputSchema` that "**MUST** be a
valid JSON Schema object (not `null`)", an optional `outputSchema`, and optional `annotations`
[mcp-tools]. A tool with an output schema "**MUST** provide structured results that conform to
this schema" in `structuredContent`, and should also return the serialized JSON as text
[mcp-tools]. Two kinds of error are kept apart: a protocol error (unknown tool, malformed
request) is a JSON-RPC error; an error of the execution (a failed API call, invalid input, a
refusal by business logic) is a result with `isError: true`, which clients "**SHOULD** provide
... to language models to enable self-correction" [mcp-tools].

The annotations are `readOnlyHint` (default false), `destructiveHint` (default true),
`idempotentHint` (default false) and `openWorldHint` (default true); the second and third are
"meaningful only when `readOnlyHint == false`" [mcp-schema]. They are hints: "clients **MUST**
consider tool annotations to be untrusted unless they come from trusted servers" [mcp-tools].

The revision 2026-07-28 is the current one [mcp-ver]. It has no sessions and no `initialize`
handshake; every request carries its protocol version. The tool list "**MUST NOT** vary
per-connection" but "**MAY** vary by the authorization presented on the request" [mcp-tools].
A server that needs state returns "an explicit handle" and takes it back as an argument (a
non-normative passage) [mcp-tools]. A change of the list is announced with
`notifications/tools/list_changed` to clients that listen for it [mcp-tools].

### 1.2 GitHub

- Tools are grouped into toolsets (`context`, `repos`, `issues`, `pull_requests`, `users` by
  default; also `actions`, `git`, `code_security`, `projects` and others) and selected with
  `--toolsets`, `--tools` and `--exclude-tools` [gh-readme, gh-src]. The README lists about 100
  tools; it gives no number, so the count is **unverified**.
- Reads of one object are bundled: `pull_request_read` takes a `method` of `get`, `get_diff`,
  `get_status`, `get_files`, `get_commits`, `get_reviews`, `get_check_runs` and others;
  `issue_read` and `issue_write` work the same way [gh-readme]. Other tools map to one endpoint
  each, such as `get_file_contents`, `create_pull_request`, `merge_pull_request` [gh-readme].
  Feature flags switch on finer tools, one per field (`update_issue_title`,
  `update_pull_request_draft_state`) [gh-docs].
- `--read-only` "will only offer read-only tools, preventing any modifications", even tools that
  were requested by name [gh-readme, gh-docs]. `--lockdown-mode` limits the content shown from
  public repositories to items whose author has push access; the README states that it "is
  **not** an authorization boundary" [gh-readme].
- Version 0.16.0 had dynamic toolsets, where the host lists and enables toolsets in answer to a
  prompt (`--dynamic-toolsets`, beta). The flag is no longer in `main.go` or the README of the
  main branch; no note on its removal was found [gh-readme, gh-src].
- In the source, `merge_pull_request` declares a JSON schema with `owner`, `repo`, `pullNumber`
  required, `merge_method` as an enum (`merge`, `squash`, `rebase`), and an optional
  `expectedHeadSha`; it sets `ReadOnlyHint: false` and no `DestructiveHint`, declares an output
  schema, and requires the scope `repo` [gh-src].

### 1.3 GitLab

- The MCP server is generally available since GitLab 19.5 (experiment until 18.6, then beta)
  [gl-mcp]. Its tools are grouped into toolsets (`meta`, which is always on, `core`,
  `merge_requests`, `work_items`, `repository`, `ci`, `wikis`, `code_security` and others)
  [gl-mcp].
- The tool reference names 82 tools, such as `get_project`, `save_merge_request`,
  `accept_merge_request`, `add_commit`, `add_branch` [gl-tools]. Older, finer reads such as
  `get_merge_request_diffs` are marked as superseded [gl-tools].
- Neither page documents arguments or results; the client reads them from the tool list of the
  protocol [gl-mcp, gl-tools].
- A header `X-Gitlab-Mcp-Server-Read-Only: true` restricts the server to reading [gl-mcp].

### 1.4 Git and Jujutsu

- The reference Git server of MCP has one tool per Git command, each with a required
  `repo_path`: `git_status`, `git_diff_unstaged`, `git_diff_staged`, `git_diff`, `git_log`,
  `git_show`, `git_branch` for reading, and `git_add`, `git_commit`, `git_reset`,
  `git_create_branch`, `git_checkout`, `git_merge` for writing [mcp-git]. Without
  `--repository` it reads and writes any repository the process can reach [mcp-git]. Whether it
  sets annotations was not checked.
- Git itself offers no agent interface. It separates plumbing, whose interface is "meant to be a
  lot more stable" because it is "primarily for scripted use", from porcelain, which is "subject
  to change" [git]. `git status --porcelain` (version 1) "is guaranteed not to change in a
  backwards-incompatible way"; version 2 only asks parsers to ignore unknown headers; `-z`
  separates entries with NUL and is recommended for machine parsing [git-status].
- Jujutsu ships no MCP server and no agent API. The project "has chosen not to host or curate
  community shareables, such as aliases, configs, AI configurations" [jj-dec], and its list of
  community tools names no MCP server [jj-tools]. What a program uses is the command line:
  templates with a `json()` function [jj-tmpl], `--no-pager`, `--quiet`, `--color never`, and
  `--ignore-working-copy`, which skips the snapshot that every command otherwise takes [jj-cli].
  `--at-op` loads the repository at an earlier operation without a snapshot [jj-oplog].

## 2. Transport

- The specification defines stdio, where "the client launches the MCP server as a subprocess"
  and the server writes nothing but MCP messages to stdout [mcp-stdio], and Streamable HTTP with
  a single endpoint [mcp-http]. HTTP servers "**MUST** validate the `Origin` header" against DNS
  rebinding and, "when running locally, ... **SHOULD** bind only to localhost" [mcp-http]. The
  older HTTP with SSE is deprecated since 2025-03-26 [mcp-http]. The header `Mcp-Session-Id`
  of the revisions 2025-03-26 to 2025-11-25 is gone in 2026-07-28; servers ignore it
  [mcp-http]. No sentence of the specification says "one server per client" for stdio; that it
  follows from the client starting the subprocess is own reasoning.
- The security page recommends that servers meant to run locally "use the `stdio` transport to
  limit access to just the MCP client" [mcp-sec].
- GitHub runs a hosted server at `https://api.githubcopilot.com/mcp/`, configured per request by
  headers (`X-MCP-Toolsets`, `X-MCP-Readonly`, `X-MCP-Lockdown`) or by path (`/readonly`,
  `/x/{toolset}`) [gh-docs]. Locally it runs as a Docker image or binary with `stdio`, one
  process per client, or as `github-mcp-server http` for a self-hosted HTTP service
  [gh-readme, gh-docs]. Whether one self-hosted process serves several users is **unverified**.
- GitLab serves `https://<host>/api/v4/mcp` over HTTP, "recommended", and stdio only through the
  proxy `mcp-remote`, which needs Node.js [gl-mcp].
- The reference Git server uses stdio by default; an option serves Streamable HTTP on
  `127.0.0.1:3001` [mcp-git].

## 3. Authentication and lifetime of tokens

### 3.1 The protocol

- "Authorization is **OPTIONAL**". HTTP transports "**SHOULD** conform"; stdio "**SHOULD NOT**
  follow this specification, and instead retrieve credentials from the environment" [mcp-auth].
- It builds on OAuth 2.1. Servers "**MUST** implement OAuth 2.0 Protected Resource Metadata
  (RFC9728)"; clients "**MUST** implement Resource Indicators" (RFC 8707); servers "**MUST**
  validate that access tokens were issued specifically for them as the intended audience" and
  "**MUST NOT** accept or transit any other tokens" [mcp-auth]. The token travels in
  `Authorization: Bearer` and never in the query string [mcp-auth]. PKCE with S256 is required
  of clients; dynamic client registration is deprecated in 2026-07-28 in favour of client ID
  metadata documents [mcp-auth].
- On lifetime: authorization servers "**SHOULD** issue short-lived access tokens", "**MUST**
  rotate refresh tokens" for public clients, and clients "**MUST NOT** assume refresh tokens
  will be issued" [mcp-auth].
- Passing a token through is forbidden; the risks named include the loss of the audit trail
  [mcp-sec]. A state handle is no authentication and should be bound to the authenticated user
  [mcp-sec].

### 3.2 GitHub

- The MCP server accepts a personal access token from `GITHUB_PERSONAL_ACCESS_TOKEN`, which
  "takes precedence over OAuth", an OAuth login whose token "is kept in memory only", or a
  GitHub App (`--app-id`, `--app-installation-id`, `--app-private-key-path`)
  [gh-readme, gh-src]. The hosted server takes OAuth or a bearer token [gh-docs].
- With a classic token the server filters its tools at startup by the scopes in the header
  `X-OAuth-Scopes`. Fine-grained tokens return no such header, so filtering is skipped and the
  API enforces the permissions; the hosted server answers with OAuth scope challenges instead
  [gh-docs].
- Lifetimes: an installation token of an app "will expire after 1 hour" [gh-app-token]; a user
  token of an app "expires after eight hours", its refresh token after six months
  [gh-user-token]; a fine-grained personal token has 30 days by default through the API,
  "infinite lifetimes are allowed but may be blocked by a maximum lifetime policy", and each
  token reaches the resources of one user or organization [gh-pat].

### 3.3 GitLab

- The MCP server takes "an OAuth access token with the `mcp` scope", or a fine-grained personal
  token with the permission to execute MCP tools. Older personal, project and group tokens are
  refused "even if their scope is set to `mcp` or `api`" [gl-mcp]. Each tool checks the
  permission of its resource as well (`save_merge_request` needs the right to create a merge
  request) [gl-mcp].
- Clients register through dynamic client registration, limited to 10 registrations per hour and
  IP address [gl-mcp].
- OAuth access tokens "expire after two hours (7200 seconds)" by default and are refreshed
  [gl-oauth]. A personal or project token expires at most 365 days ahead, at midnight UTC
  [gl-pat, gl-prat]; a feature flag that is off by default (`buffered_token_expiration_limit`)
  raises the maximum to 400 days [gl-pat]. A project token creates a bot user [gl-prat]. Service
  accounts "represent non-human entities", take no seat, and authenticate with a personal token,
  which may have no expiry if the instance allows it [gl-sa].
- The composite identity "combines two identities into a single token": the service account of
  the agent and the human who started the request [gl-ci]. "The agent can perform actions that
  only the service account and the triggering user have access to do", which "prevents privilege
  escalation by either" [gl-ci]. Its OAuth tokens are restricted to the scopes `ai_workflows`
  and `mcp`, and the user's id is carried in the scopes [gl-ci]. Its lifetime is **unverified**;
  the page calls it one-time.

### 3.4 Git and Jujutsu

Neither authenticates; identity is configuration. Git takes the author and committer from
`GIT_AUTHOR_NAME`, `GIT_COMMITTER_NAME` and their siblings, which override `user.name` [git].
Jujutsu takes `JJ_USER` and `JJ_EMAIL` for the author and `JJ_OP_USERNAME`, `JJ_OP_HOSTNAME`
for the operation log [jj-config].

## 4. What a call log records

- **The protocol.** Clients "**SHOULD** ... log tool usage for audit purposes"; "there
  **SHOULD** always be a human in the loop with the ability to deny tool invocations"
  [mcp-tools]. The security page asks to log elevations of scope with correlation IDs and to log
  all use of stdio proxies [mcp-sec]. The protocol's own logging feature is deprecated in
  2026-07-28; the migration path is stderr for stdio and OpenTelemetry [mcp-sec].
- **GitHub.** The audit log records for events made with a token a `hashed_token` ("SHA-256 hash of
  the token used for authentication"), the `programmatic_access_type`, and the `token_scopes`, and
  it can be searched by the hash [gh-audit-token]. The page of the enterprise lists `token_id` and
  `user_agent` among the common fields without defining them [gh-audit-ent]. An `api.request` event
  with method, route, path, status and remaining rate limit exists only in the stream of an
  enterprise, after it is switched on, and only for security-relevant endpoints [gh-audit-ent]. Many
  events carry a field `actor_is_agent`, which the page does not define [gh-audit-ent]. No event
  names an MCP call; a call appears as an API request of its token. The local server logs, with
  `--log-tool-calls`, "tool name, duration, and outcome (never arguments or results)" [gh-src].
- **GitHub, coding agent.** "The cloud agent's commits are authored by Copilot, with the human
  who started the task marked as the co-author"; the commits are signed, and "each commit message
  includes a link to the agent session logs" [gh-copilot]. The agent pushes to one branch only,
  workflows on its pull requests need approval by a user with write access, a session lasts at
  most 59 minutes, and its built-in MCP server reaches only the repository it works in
  [gh-copilot].
- **GitLab.** Audit events carry `author_id`, `entity_id`, `entity_type`, `event_name`,
  `created_at`, and details with author name and email, target, IP address and entity path
  [gl-audit]. They are "retained indefinitely" [gl-audit]. For agents, events record "the method
  and path of REST API requests made with the `ai_workflows` token scope", REST only, not GraphQL
  or Git operations; the API log carries `meta.scoped_user` for requests of a composite identity
  [gl-ci]. In a commit of an agent the service account is the author and the human the
  committer; a merge request is attributed to the human [gl-ci]. Whether ordinary audit events
  record the token is **unverified**. Personal tokens record their last use and the last five
  IP addresses [gl-pat].
- **Git.** The reflog records per reference "oldsha1 SP newsha1 SP committer TAB message", the
  committer with name, email and date [git-update-ref]. It is a log of reference updates, not of
  commands, and names no host. Attribution of agents to commits rests on trailers, a key and value
  separated by a colon [git-trailers]; `Co-authored-by` is a convention of GitHub, not of Git
  [gh-coauthor]. Claude Code adds `Co-Authored-By: <model name> <noreply@anthropic.com>` by default
  and a line of plain text to pull request descriptions, both configurable through `attribution`;
  the instructions of a project, such as a `CLAUDE.md`, take precedence unless the line is set in
  managed settings [cc-attr]. The attribution of OpenAI Codex was found only in third-party blogs
  and is **unverified**.
- **Jujutsu.** The operation log records "metadata about the operation, such as timestamps,
  username, hostname, description" [jj-oplog]. The stored metadata holds start and end time,
  description, host name, user name, whether the operation is a snapshot, the name of the
  workspace, and a map of string attributes, set through `Transaction::set_attribute` [jj-proto].
  Templates expose them (`.user()`, `.time()`, `.attributes()`) [jj-tmpl]. No model or session
  field exists; the attributes are free text.

No source records a model version as a field of its own. GitLab records the agent and the human,
GitHub the token and, for its own agent, the human as co-author; the session appears only as a
link to session logs (GitHub) or not at all.

## 5. Rate limits

- **The protocol.** "Servers **MUST**: Validate all tool inputs; Implement proper access
  controls; Rate limit tool invocations; Sanitize tool outputs"; clients **SHOULD** implement
  timeouts [mcp-tools]. The specification names no unit or number.
- **GitHub REST API** [gh-rate]. Primary limits: 60 requests per hour without authentication,
  5,000 per hour per user, at least 5,000 per app installation (plus 50 per repository beyond 20,
  up to 12,500; an increase per user for installations on an organization was not recorded when
  the page was read), 15,000 on Enterprise Cloud, and 1,000 per hour per repository for
  `GITHUB_TOKEN`. Secondary limits: "no more than 100 concurrent requests", 900 points per
  minute for REST (a read costs 1, a write 5), 90 seconds of CPU per 60 seconds, and 80 requests
  that create content per minute and 500 per hour. The MCP server documents no limit of its own.
- **GitLab.com** [gl-rate]. Authenticated API requests are limited per user by plan: 5,000 per
  hour and 100 per minute (Free), 15,000 and 1,250 (Premium), 25,000 and 2,000 (Ultimate), under
  a global ceiling of 2,000 per minute per user. The only limit per token is 60 requests per hour
  for an expired token.
- **GitLab MCP** [gl-mcp]. Requests to `POST /api/v4/mcp` are limited per user by the plan of
  the namespace: 60 per minute and 3,600 per hour (Free), 600 and 5,000 (Premium, Ultimate).
  "These limits apply for each user, not for each client or token", and a request refused by the
  minute limit still counts toward the hour. The security tools have their own limits (60 reads,
  20 writes per minute) and answer with a tool result `rate_limited`, not an HTTP 429. On
  self-managed instances one limit for the whole instance is off by default.
- Git and Jujutsu have no rate limits.

## 6. Concurrency of several agents

Chapter 9 asks how parallel agents behave in a conflict. The sources answer only for Jujutsu.
"To avoid depending on lock files, Jujutsu takes a different approach by accepting that
concurrent changes can always happen"; "the operation cannot fail to commit", the log "becomes
non-linear if there are divergent operations", and the next command merges the views three-way
on their common ancestor [jj-conc]. The same page warns that "repository corruption is possible
because the backend is not entirely lock-free" when a repository is synchronised by tools such
as rsync [jj-conc]. GitHub's `merge_pull_request` takes an optional `expectedHeadSha`, a
compare-and-swap on the head of the pull request [gh-src]. GitHub confines its coding agent to
one branch [gh-copilot]. Beyond these points, no source read for this note documents what happens
when two agents of one user write at once.

## 7. What the design tickets may take over or may want to avoid

This section maps the facts onto Stemma. Every bullet is own reasoning, an inference from the
sources and the ADRs of this repository; none of it is stated by a source, and it decides nothing.

- **Granularity.** Both hosts arrive between the extremes: bundled reads per object, one write per
  operation, toolsets to keep the list short, and a read-only switch. The hint `readOnlyHint` does
  not follow the split of ADR-002 and the command line reference into commands with and without an
  actor. The commands without an actor read, such as `log`, `op log` and the list forms of `branch`
  and `tag`. But several commands that look like reads either write or need an actor: `status` and
  `diff` against the working copy take a snapshot and write an entry of the operation log (ADR-011);
  `diff` with two IDs, `pr show --remote` and `activity` need an actor although they write nothing;
  and the plans `purge` without `--apply`, `op restore --dry-run` and `switch --dry-run` change no
  reference, yet have an actor and ask the authorizer (ADR-002, chapter 12). Annotations are
  untrusted for the client [mcp-tools], so they can describe the authorization of Stemma but cannot
  replace it.
- **Expected values.** GitHub's `expectedHeadSha` is a compare-and-swap on an expected commit,
  as Stemma's local reference changes are (`update_branch(name, expected, new, ...)`, ADR-008).
  A ref update on a hub names the previous record entry instead of a bare commit, so that a
  value that returns (A, B, A) does not count twice (ADR-025); no source has an equivalent.
- **Results and errors.** `outputSchema` and `structuredContent` would carry the JSON output of
  ADR-018. The split of MCP does not match the exit codes of ADR-018: MCP counts invalid input
  as an error of the execution (`isError`), while ADR-018 gives wrong arguments the code 2; and a
  boolean `isError` cannot say "made, but not finished" (3), "damage, do not retry" (5), or "a
  lock is held, retry later" (6). The code would have to travel in the structured content.
- **Transport and credentials.** A local stdio process takes its credentials from the
  environment [mcp-auth]. In Stemma two things would come from there: the actor text from
  `--actor` or `STEMMA_ACTOR`, which is a claim and "proves nothing about who runs the command"
  (ADR-002), and the key of the actor in a file or an `ssh-agent`, which is the credential
  (ADR-024). Over HTTP the specification builds on OAuth 2.1 with audience-bound tokens if
  authorization is used; Stemma's hub issues a short-lived token after a signed challenge
  (ADR-024), which is no OAuth flow. Whether an MCP server over HTTP must speak OAuth or may keep
  the challenge is a question for the ticket on authentication; the specification makes
  authorization optional [mcp-auth].
- **Sessions.** MCP no longer has sessions, but an agent actor carries a `session` (ADR-002; a
  human actor has none). The session comes with the actor, not from the transport; nothing in
  the protocol supplies it.
- **Identity.** GitLab's composite identity and Stemma's sponsor address the same problem: an
  agent acts within the rights of its human. GitLab joins both in a token per run (its lifetime
  is unverified, section 3.3); Stemma binds them once in the register through the co-signature
  of the sponsor (ADR-002, ADR-004, ADR-024), and ADR-024 deliberately builds no time-limited
  delegation by the sponsor for a key of one run. GitHub has no such binding in the token; its
  agent names the human as co-author in the commit only.
- **Call log.** No external source logs the model version or the session as fields, and GitHub
  logs neither arguments nor results of a tool call. Stemma's operation log records the actor,
  with model, session and sponsor for an agent, for every change of a pointer (ADR-002,
  ADR-011), including the snapshot that `status` and `diff` against the working copy take;
  the other reads and the plans write no entry, and `Repository::apply_checkout` writes the working
  directory without an actor (ADR-002). Chapter 9 sets the goal that every call is authorized
  and logged (translated from the German). Both halves go beyond the current design, since a
  local read calls no hook (ADR-002), and beyond what any source does. Whether reads are logged,
  where, and whether arguments are, is open. Jujutsu's free attributes on an operation show one
  way to attach data without a change of the schema.
- **Concurrency.** Section 6 shows Jujutsu accepting concurrent operations and merging them
  afterwards. Stemma already decided the other way locally: one write owner per branch with a
  lease (ADR-004, rule 1), one lock of the references that fails at once with `Locked`
  (ADR-008), and the exit code 6 for "retry later" (ADR-018). What an MCP tool reports for a held
  lock, and whether it waits, is open.
- **Rate limits.** The units of the sources differ: per user (GitHub, GitLab), per app
  installation and per repository (GitHub), and per user for the MCP endpoint of GitLab, which
  states that it counts "for each user, not for each client or token" [gl-mcp]. A limit per
  actor, as chapter 9 asks, needs an identity that is proven: on a hub that is a register entry;
  in a local repository the actor is only a claim (ADR-002). A limit as a tool result
  (`rate_limited`) instead of a transport error is the variant that the model sees and can react
  to [gl-mcp].
- **To avoid.** Only the first item is a rule of a source: a token passed through to another
  service [mcp-sec]. The others are cautions drawn from the sources: a mode that looks like a
  boundary but is none, as GitHub's lockdown mode states of itself [gh-readme]; a server that
  reaches every repository of the process, as the reference Git server does without
  `--repository` [mcp-git]; and bearer tokens without expiry, which GitHub and GitLab allow for
  personal tokens and service accounts [gh-pat, gl-sa]. This concerns bearer tokens only: the key
  of an agent in the register is long-lived by design and protected by revocation and its role
  (ADR-024).

## 8. Open points of this note

- The quoted wording came through a summarising fetch and was not compared with the pages.
- Neither tool reference states a number: both counts (about 100 for GitHub, 82 for GitLab) were
  made from the lists, and GitHub's is approximate.
- Not read: the removal of dynamic toolsets in the GitHub server, the definition of
  `actor_is_agent`, `token_id` and `user_agent`, the lifetime of GitLab's composite token, the group
  token page of GitLab, `git for-each-ref --format`, the description of `core.logAllRefUpdates`, and
  the MCP pages of 2025-11-25 that still describe sessions.
- The commit attribution of OpenAI Codex is documented only by third parties.
