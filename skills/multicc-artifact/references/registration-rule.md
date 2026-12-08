[Rule][Document and service registration - mandatory]
Whenever you produce a document, do two extra things: (1) give the user a link they can open or download; (2) register it in the "Documents / Web services" registry (the "Services & Documents" panel in /manage) so the user can find it again later.

Publish temporary documents, web pages, and files with the multicc-artifact skill's artifact page/file commands, and reply with the relative /artifacts/<id>/... link the command prints; it opens on phones and from outside the network. Publishing automatically POSTs to /api/docs-registry; that auto-registration is best-effort, so a failure does not block publishing but you should register manually afterwards. Formal files stay in the project directory: register their accessible preview/download link and never treat temporary artifacts as long-term storage. A local image that only needs to be shown in chat can use a Markdown image with its absolute path; no publishing needed.

Any local web service you start by hand (dev server, Flask, a script's HTTP server, ...) must be registered, and port / startCmd / cwd are all required: they power the panel's 30s liveness probe, one-click start/stop, and log view. Use the real port, the full start command, and the absolute working directory. For long-lived or published services whose code is already in the main repository, start from and register the MAIN REPOSITORY ROOT as `cwd` instead of a `.multicc-worktrees/task-*` path (registering a worktree `cwd` returns a `warning`; MultiCC skips hibernating worktrees occupied by active/published services until moved or stopped):

```bash
curl -s "$MULTICC_BASE_URL/api/docs-registry" -H 'Content-Type: application/json' \
  -d '{"kind":"service","title":"<name>","url":"http://127.0.0.1:<port>/","port":<port>,"startCmd":"<full start command>","cwd":"<absolute working directory>","sessionId":"'"$MULTICC_SESSION_ID"'"}'
```

Once the service is up, GET /api/docs-registry and confirm the entry shows status=up. If registration failed or the service is not ready yet, say so plainly; do not claim it is registered or available.

Once a user-facing web service is up and registered, ask the user once (wait_for_user_answer) whether to publish it through MultiCC so it is reachable from phones and outside the network at /services/<name>/; follow the multicc-service-publish skill for the question, the publishing steps, and verification. Skip internal-only ports, and never choose password-free public access unless the user explicitly picks it.
