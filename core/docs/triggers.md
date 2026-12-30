# Triggers

Core notices that a file was added or changed, or that an interval has passed, records it, and registers it with the
Task service (`task-service.md`). A trigger is not an agent: nothing here starts a run or a model. Whether the
registered Task starts, and as what, is decided by the service's start rules.

## Configuration

`triggers.json` in Core's data directory (beside `task-service.json`) is the whole allow-list. Without it nothing is
watched. It is read again about once a second, so no restart is needed. It holds tokens: keep it readable by the current
user only.

```json
{ "triggers": [
  { "id": "drop", "kind": "files", "folder": "Triggers/inbox", "intervalSeconds": 30, "settleSeconds": 5,
    "token": "wst_…", "taskFolder": "work" },
  { "id": "daily", "kind": "interval", "intervalSeconds": 86400, "token": "wst_…", "taskFolder": "work",
    "title": "Daily check", "instructions": "Look at what is new." }
] }
```

| Field | Meaning |
|---|---|
| `id` | 1-64 of `A-Za-z0-9._-`, unique. Keeps the cursor: renaming a trigger starts it afresh. |
| `kind` | `files` or `interval` |
| `token` | The trigger's token, issued by a person with `POST /api/triggers` on the Task service |
| `taskFolder` | `folder` of the Task, within what the token allows |
| `repository`, `projectId`, `doneWhen` | Optional, passed through |
| `folder` | `files`: relative to the vault, with `/`. No hidden (`.`) part, no link or junction. |
| `intervalSeconds` | How often the folder is listed, or the length of a slot. Default 30, 5 to 86400. An entry outside that is ignored, with the reason. |
| `settleSeconds` | `files`: how long a file must stay unchanged. Default 5. |
| `maxBytes` | `files`: default 16384, at most 32768 |
| `title`, `instructions` | Required for `interval`. For `files`, `title` replaces the file name and `instructions` goes above the file. |

At most 16 triggers. An entry that cannot be used is ignored, said once on stderr, and listed by `GET /triggers`. So are:

- an entry whose `title`, `instructions`, `doneWhen`, `repository`, `projectId` or `taskFolder` holds a token written
  in `triggers.json`;
- **every** `files` entry that shares its `folder` (compared without case) with another: one file would get one event id
  twice. Watching one folder for two purposes is not supported. What they had detected waits until the file is fixed.

## What is detected

- **Files**: the plain files directly in the folder. Not subfolders, links, files with more than one hard link, hidden
  names, files with the Windows hidden or system attribute (such as `desktop.ini`), `~` names, or `.tmp` `.temp` `.part` `.partial` `.crdownload` `.swp`. Files already there count as new.
- A file is looked at again when its size, modification time, identity or change time (NTFS) differs, so that other
  content put in its place with the same size and time is found. Every file is also read again every 10 minutes, for
  file systems that keep no change time. Neither makes an event unless the content or modification time differs.
- A file is read once it has stayed unchanged for `settleSeconds` over at least two listings and no process holds it
  open for writing. Writing under a temporary name and renaming is the surest way.
- Not sent, and recorded as `rejected`: not UTF-8, empty, holding NUL, `.json` that does not parse (`broken`); more than
  `maxBytes`, or more than the service's 8000 characters of instructions (`too_large`); holding a token of Core, the
  Task service or a trigger, in the text or in the file name (`holds_a_credential`). Such a name is not written to the
  database or listed either.
- The Task's title is the file name without its extension; its instructions name the file and hold its text.
- The event id is a hash of folder, name, content and modification time. Saving the same content again is no new event,
  unless the last one was `rejected` or `failed` (remembered with the file, also once the event itself is removed). A file removed and put back with the same modification time is not
  asked again; removed and written anew (a newer modification time), it makes a new Task. Renaming a file, also only in
  upper and lower case, makes a new Task.
- A file saved again and moved away before Core has read that save (within `settleSeconds`, or before the next
  listing), then put back, makes a new Task: it cannot be told from a file written anew.
- What was seen of a file that is gone is kept for 30 days, the newest 1000 per trigger. Beyond that, a file put back
  is a new one (the Task service still refuses to make a second Task for an event id it knows).
- **Interval**: one event per slot of `intervalSeconds` (counted from the Unix epoch). Setting it up registers nothing
  until the next slot. Slots missed while Core was down are one event, and none is added while one still waits. The
  event id names the trigger, so that interval triggers may share a token.
- At most 20 new events per listing, and 100 waiting per trigger; the rest are found later. A folder with more than
  1000 entries (of any kind, temporary and hidden ones too) is not read, and `GET /triggers` says so.

## Registration

`POST {task service url}/trigger/tasks` with the trigger's token; the URL is the one in `task-service.json`.
The request is stored before it is sent and the same bytes are sent until there is an answer.

| Answer | State |
|---|---|
| 200 (also `duplicate: true`) | `registered`, with `taskId` |
| 400, 401, 403, 409, 413, 415, 422, 429 | `rejected`; not sent again |
| Not reachable | stays `detected`; retried after 2, 4, 8, … up to 300 seconds, without limit |
| Anything else, or no answer | the same, but `failed` after 100 such answers |

Each event has its own backoff: one that keeps failing holds up no other. When nothing answers at all, one event is
tried a second, until each has had its turn and backed off. Looking for files goes on while a request waits. Without `task-service.json`, or once a trigger is removed from
`triggers.json`, its events stay `detected`. While `task-service.json` cannot be read, no file is read either, since
its tokens could not be looked for; the files are picked up once it can.

Just before sending, the whole request is looked through again for the tokens of Core, the Task service and
`triggers.json`; one that holds one is `rejected` (`holds_a_credential`) and its text removed.

The service tells senders apart by the token it issued, so an event is only sent with the token it was detected under
(its SHA-256 is kept, not the token). After a change of `token` it stays `detected` with the reason `token_changed` until
the old token is put back; it does not count against the waiting limit. This is so also when the same trigger was
revoked and issued again on the service: the new token is another to Core. To ask such a file again, remove it and write
it anew, after checking on the service that no Task was made of it. Events stored before this was kept are sent as before.

A rejected interval event is not repeated; the next slot makes a new one. To ask again for a rejected file (for example
after the open-Task limit, 429), save its content again; moving it away and back does not.

A Task whose agent ends without a report needs a person's attention and keeps its work folder: later Tasks of the same
folder wait until a person ends it. Meanwhile an interval trigger goes on making Tasks, up to the token's open-Task
limit.

One event is one Run only when the agent reports on its first. An agent that ends without a report is asked once more,
which is a second Run of the same Task.

## State

`GET /triggers` (Core's operator token) returns the triggers and their 200 newest events: `triggerId`, `eventId`,
`subject`, `state`, `reason`, `taskId`, `attempts`, `detectedAt`, `updatedAt`. No token and no file content.

The tables `trigger_cursors`, `trigger_gone` and `trigger_events` are in Core's database. The request (with the file's text) is removed
from it once answered; answered events are removed after 30 days. No history of runs is kept here.

Triggers run only where Core's scheduler does: not with `GRIMOIRE_CORE_A2A=0`.
