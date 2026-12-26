# Remote replay workers in Claude cloud sessions

Each session downloads the worker from the server, simulates matches on its 4 vCPUs and sends the results back. All workers share one OpenFront request budget, managed by the server.

## Set up once

**1. A separate worker token**, so it can be revoked without touching the other workers. Create it on your PC:

```bash
node -e "const t=require('crypto').randomBytes(32).toString('hex');console.log('token :',t);console.log('sha256:',require('crypto').createHash('sha256').update(t).digest('hex'))"
```

Put the `sha256` line in `/opt/hvn-elo/.env` on the server as `REPLAY_WORKER_TOKEN_2_SHA256` and restart the service. Keep the token for step 3.

**2. A cloud environment** (claude.ai/code, environment settings) with custom network access and these allowed domains, plus the default package managers:

```
helios.numb.dev
api.openfront.io
raw.githubusercontent.com
nodejs.org
```

**3. Two network secrets** in that environment. They are added to requests outside the machine, so the session never sees them:

| Host | Header | Prefix | Value |
| :--- | :--- | :--- | :--- |
| `helios.numb.dev` | `Authorization` | `Bearer` | the token from step 1 |
| `api.openfront.io` | `Authorization` | `Bearer` | an OpenFront key (`ofdata_...`) |

**4. One environment variable:** `OPENFRONT_USER_AGENT` = your registered bot name. It is not a secret.

If network secrets are not available to you, set `REPLAY_WORKER_TOKEN` and `OPENFRONT_API_KEY` as environment variables instead. Anyone who can use the environment can then read them.

## Start a session

Start a session in that environment with this repository and paste:

> Run `bash worker/cloud-worker.sh --check`. If it fails, show me the message and stop.
> If it passes, run `bash worker/cloud-worker.sh` again and again, one run at a time, each with a 10-minute timeout. Do not change any files and do not read the output beyond the last lines. Stop when it exits with code 3, 4 or 5, or when it reports that no matches are left, and tell me why.

Start **one** session first. When its matches show up as verified on `/replay`, start the others. Sessions name themselves (`cloud-…`), so nothing has to be changed per session.

Good to know:

- A run works for 9 minutes, finishes or returns its matches and exits. If a session is paused in the middle, its matches go back to the queue when their lease ends.
- A session pauses when nobody uses it, so the chat has to keep starting runs. That counts towards your Claude usage.
- On a server of your own, `cloud-worker.sh --minutes 600` runs without interruption.

## Exit codes

| Code | Meaning | What to do |
| :--- | :--- | :--- |
| 0 | Time is up, or no work is left | Start the next run |
| 1, 2 | Something is missing on this machine, or a wrong option | Read the message |
| 3 | Worker token or OpenFront key rejected | Check the secrets |
| 4 | A host is blocked or downloads keep failing | Check the allowed domains |
| 5 | The worker is older than the server accepts | Start again; it downloads the new version |
| 75 | A run is already active on this machine | Wait for it |

A blocked host, a bad key or a rate limit never marks a match as failed.

**403 from `helios.numb.dev`** although the domain is allowed: Cloudflare is challenging the request. Add a WAF skip rule for the path `/api/worker/*`. The path stays protected by the token.

## The bundle

`GET /api/worker/bundle` (worker token required) returns the worker, the engine versions that stored matches need, and the licence. It contains no secrets and no match data. The server rebuilds it every 30 minutes if something changed. If an engine version could not be built, the build log names it and remote workers skip its matches. `cloud-worker.sh` checks its SHA-256 before unpacking. Maps are fetched from OpenFront's public repository when needed and checked against their Git hash.

The engine is © OpenFront and Contributors, AGPL-3.0. This project is unofficial and not affiliated with OpenFront.
