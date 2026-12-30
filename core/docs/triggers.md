# Triggers

Core notices that a file was added or changed, or that an interval has passed, records it, and registers it with the
Task service (`task-service.md`). A trigger is not an agent: nothing here starts a run or a model. Whether the
registered Task starts, and as what, is decided by the service's start rules.

## Integration gate

Triggers need the Task service's `POST /trigger/tasks` and its issued trigger tokens (wordstation, pull request
Naradice-lab/wordstation #53). Core may be merged and run without it: **leave `triggers.json` absent**, and nothing is
watched, detected or sent. Do not set up a trigger on an installation that does real work until the integration gate has
passed: the paired service in place, and the end-to-end check with it (isolated service, synthetic provider: one Task and
one Run per event, also over a lost answer and a restart) accepted for the heads being deployed. It includes the automatic
re-sending after a full trigger's 429 (*No room at the service*), checked against the service that answers so.

After **both** changes are merged, run that end-to-end check again on the final heads, with at least: an event whose answer
was lost is found again while the trigger is full; the others are sent once there is room; a restart in between; no
second Task or Run. Until then leave `triggers.json` absent.

What fills a trigger (`maxOpen`): every Task of it that is not done, cancelled or stopped, so also one that waits for
approval or assignment or needs attention. Known limit: a Task whose agent ended without a report also keeps its work
folder, so later Tasks of that folder do not start and count as open until a person ends it.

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
| `maxHeld` | How many held events (see *Held events*) stop the trigger from detecting. Default 20, 1 to 1000. |
| `maxWaiting` | How many events waiting for room at the service stop the trigger from detecting. Default 200, 1 to 10000. |
| `maxRetrySeconds` | The longest wait between tries of a full service, unless it asks for more. Default 900, 1 to 86400. |
| `title`, `instructions` | Required for `interval`. For `files`, `title` replaces the file name and `instructions` goes above the file. |

At most 16 triggers. An entry that cannot be used is ignored, said once on stderr, and listed by `GET /triggers`. So are:

- an entry whose `title`, `instructions`, `doneWhen`, `repository`, `projectId` or `taskFolder` holds a token written
  in `triggers.json`;
- **every** `files` entry that shares its `folder` (compared without case) with another: one file would get one event id
  twice. Watching one folder for two purposes is not supported. What they had detected waits until the file is fixed.

A database made by a build of this feature up to d743678, none of which was released, is not carried over: only a new
installation is supported. Should carrying one over ever be needed, its waiting events, whose sender cannot be told,
have to be held until they are compared with the service; that is not designed.

## What is detected

- **Files**: the plain files directly in the folder. Not subfolders, links, files with more than one hard link, hidden
  names, files with the Windows hidden or system attribute (such as `desktop.ini`), `~` names, or `.tmp` `.temp` `.part` `.partial` `.crdownload` `.swp`. Files already there count as new.
- A file is looked at again when its size, modification time, identity or change time (NTFS) differs, so that other
  content put in its place with the same size and time is found. Every file is also read again about every 10 minutes, for
  file systems that keep no change time. The 10 minutes are counted from Core's start and looked at when the folder
  is listed: with a longer `intervalSeconds`, or a Core restarted more often than that, no detection within 10
  minutes is promised. Neither makes an event unless the content or modification time differs.
- A file is read once it has stayed unchanged for `settleSeconds` over at least two listings and no process holds it
  open for writing. Writing under a temporary name and renaming is the surest way.
- Not sent, and recorded as `rejected`: not UTF-8, empty, holding NUL, `.json` that does not parse (`broken`); more than
  `maxBytes`, or more than the service's 8000 characters of instructions (`too_large`); holding a token of Core, the
  Task service or a trigger, in the text or in the file name (`holds_a_credential`). Such a name is not written to the
  database or listed either.
- The Task's title is the file name without its extension; its instructions name the file and hold its text.
- The event id is a hash of folder, name, content and modification time. Saving the same content again is no new event,
  unless the last one was `rejected` or `failed` (remembered with the file, also once the event itself is removed). If it may have reached the service, that same event is sent again instead (see *Asking again*). A file removed and put back with the same modification time is not
  asked again; removed and written anew (a newer modification time), it makes a new Task. Renaming a file, also only in
  upper and lower case, makes a new Task.
- Changing the `id` of a `drop` (`files`) trigger starts it afresh: every file there is new, also one whose event
  was not answered yet and may have made a Task. Check the service before renaming.
- A file saved again and moved away before Core has read that save (within `settleSeconds`, or before the next
  listing), then put back, makes a new Task: it cannot be told from a file written anew.
- What was seen of a file that is gone is kept for 30 days, the newest 1000 per trigger. Beyond that, a file put back
  is a new one (the Task service still refuses to make a second Task for an event id it knows).
- **Interval**: one event per slot of `intervalSeconds` (counted from the Unix epoch). Setting it up registers nothing
  until the next slot. Slots missed while Core was down are one event, and none is added while one still waits (one
  held for a changed token does not count: the slots go on under the new token until `maxHeld`). The
  event id names the trigger, so that interval triggers may share a token.
- At most 20 new events per listing, and 100 waiting per trigger; the rest are found later. A folder with more than
  1000 entries (of any kind, temporary and hidden ones too) is not read, and `GET /triggers` says so.

## Registration

`POST {task service url}/trigger/tasks` with the trigger's token; the URL is the one in `task-service.json`.
The request is stored before it is sent and the same bytes are sent until there is an answer.

| Answer | State |
|---|---|
| 200 (also `duplicate: true`) | `registered`, with `taskId` |
| 429 without `retryable: false` | waits for room (`waiting_capacity`) and is sent again, without limit |
| 400, 401, 403, 409, 413, 415, 422, and 429 with `retryable: false` | `rejected`; not sent again |
| Not reachable | stays `detected`; retried after 2, 4, 8, … up to 300 seconds, without limit |
| Anything else, or no answer | the same, but `failed` after 100 such answers |

Each event has its own backoff: one that keeps failing holds up no other. When nothing answers at all, one event is
tried a second, until each has had its turn and backed off. Looking for files goes on while a request waits. Without `task-service.json`, or once a trigger is removed from
`triggers.json`, its events stay `detected`. While `task-service.json` cannot be read, no file is read either, since
its tokens could not be looked for; the files are picked up once it can.

Just before each request, `triggers.json` and `task-service.json` are read again and the whole request is looked
through for the tokens of Core, the Task service and `triggers.json`; one that holds one is `rejected`
(`holds_a_credential`) and its text removed. Reading again and sending are not one step: a change made after the reading,
also while the request is on its way, does not reach that one request. It holds for the ones after it.

## Held events

The service tells senders apart by the token it issued, so an event is only sent with the token it was detected under
(its SHA-256 is kept, not the token). An event that waits for a person rather than for the service is **held**: it
stays `detected` and is never sent or removed by itself.

| Reason | Why | How it ends |
|---|---|---|
| `token_changed` | `token` is another one now. So also when the same trigger was revoked and issued again on the service. | Put the old token back, or see below. A token reissued under the same issuer id on the service is held too: check there, then write the file anew. |
| `sender_unknown` | Stored by an earlier build that kept no token, sent, and not answered usably: the service may have made a Task. Not sent with any token. | See below |
| `not_set_up` (only in the counts) | Its trigger is not in `triggers.json`, is set aside, or the file cannot be read | Set the trigger up again |

### Asking again

Each held event either **cannot have reached** the service (never sent, the service not reachable, or turned down) or
**may have** (no answer, a timeout, an answer that could not be used, a conflict, or Core stopped between sending and
writing down the answer; this is kept in the database, also across restarts). Core cannot tell a service that will not
register a request any more from one that still will. **For the second kind, finding no Task on the service does not
make it safe to ask anew.**

- Put the original token back: the same event is sent again, and the service answers with its Task if it has one.
  This is the safe way. A held event left in place is sent again whenever its token comes back, also after the file was
  asked anew under another event.
- To make a new request while the event stays held: saving the same content again does nothing. Remove the file, wait
  until Core has listed the folder without it, then write it anew with a newer modification time. Do this only when the
  request cannot have reached the service, or a second Task is acceptable.

To give held events up:

```
POST /triggers/discard   {"triggerId": "drop", "dryRun": true}      (Core's operator token)
POST /triggers/discard   {"triggerId": "drop", "expectedCount": 3}
POST /triggers/discard   {"triggerId": "drop", "acceptUnknownResult": true}
POST /triggers/discard   {"triggerId": "drop", "waitingCapacity": true}
```

Every held event of that trigger becomes `rejected` (`discarded`), its text is removed, and it is not sent. There is no
choosing among them and no undoing, and a Task the service already made stays. `dryRun` changes nothing and answers
`count`, `eventIds`, `resultUnknown` (`count`, `eventIds`: those that may have reached the
service), `sending` and `checkedAt`. With `expectedCount`, nothing is given up (409) unless exactly that
many would be. The answer is `{"discarded": n, "sending": m}`: an event whose request is on its way at that moment is
not given up, is not in `n`, and becomes what the service answers; ask again if it is still held afterwards. Events
that only wait for the service are left, and so are those that wait for room unless `waitingCapacity` is true.

While one of them may have reached the service, nothing is given up: 409 with `reason: "result_unknown"`, unless
`acceptUnknownResult` is true. Such an event becomes `rejected` (`discarded_unknown`) and **keeps its event id and
token**: saving the file again with the same content sends that same event, not a new one, so the service makes no
second Task of it. It is sent only under the token it was first sent with; under another it is held again
(`token_changed`). So too a `failed` event, or one turned down after a try that may have arrived.

Limits of this: the service tells events apart by the issuer id as well as the event id, so a Task made under another
issuer is not seen. It holds only for the same file name and content: other content, another name, or a file forgotten
(gone for 30 days) is a new request. An interval trigger's next slot is a new event in any case.

It answers 409 for a trigger that is set aside, and while `triggers.json` is missing or cannot be read. A trigger taken
out of a file that can be read is not set up, and all its waiting events can be given up.

Once `maxHeld` events of a trigger are held for its token (`token_changed`, `sender_unknown`), it **detects nothing
new** and `GET /triggers` says so, until they are resolved. An interval trigger goes on with one event for the slots
missed. A change of token can hold up to 100 waiting events at once, more than `maxHeld`.

Events an earlier build stored and never had answered unusably (not sent, or the service not reachable) are bound to
the token in use when Core first looks at them. One limit: if that build stopped between sending a request and writing
down the answer, the event looks never sent.

`failed` means no usable answer, not that no Task was made. Saving the file again sends the same event again.

A rejected interval event is not repeated; the next slot makes a new one. To ask again for a rejected file, save its
content again, at any later time (also after the event itself is removed, 30 days on); moving it away and back does not.

### No room at the service

A trigger may have only so many unresolved Tasks on the service (`maxOpen`, set when its token is issued). Above that
the service answers 429 with `Retry-After` and `{"error":"trigger_open_limit","retryable":true,"retryAfterSeconds":N,
"maxOpen":N}`. A 429 that says nothing of `retryable` (a service from before it did) is taken the same way. Such an event
is **not** refused:

- It keeps its text and event id, also across restarts, and `GET /triggers` shows it as `waiting_capacity`. The same
  request is sent until it is taken, so it becomes one Task.
- The wait grows from what the service asks (60 s where it does not say): N, 2N, 4N, …, at most `maxRetrySeconds`.
  Where the service names N (the larger of `Retry-After` and `retryAfterSeconds`), **that request is never sent again
  sooner than N**, whatever else happens, also when `maxRetrySeconds` is smaller. Two exceptions: more than 86400 s is
  taken as 86400 s; and the 60 s assumed where nothing is named is cut by a smaller `maxRetrySeconds`. A
  `Retry-After` given as a date is not read.
- **One of the waiting requests of the trigger is tried**, the oldest; the others, also newly detected ones, wait.
  They are sent once the service decides: it takes the one tried, or turns it down for another reason than room.
  **A try that decides nothing** (the service not reached, no answer, a timeout, 503, …) releases none: the same one is tried again, no
  sooner than the interval of the last "no room". If it is given up after too many such answers, the next one is tried
  after that interval. Other triggers are not held up.
- **An event the service may already have** (an answer lost, a timeout, a stop before the answer was written down) does
  not wait for room: it is sent on its own schedule, because a full service still answers an event it knows with its
  Task. What is answered to it says nothing about room, unless it is the one tried for the waiting ones. That one also
  may have arrived after an answer that decided nothing, so giving it up needs `acceptUnknownResult`.
- At `maxWaiting` such events the trigger **detects nothing new** and `GET /triggers` says so. Nothing is dropped; files are
  found once there is room. Events already detected when the service first said no (up to 100) wait also above a smaller
  `maxWaiting`.
- **Interval:** nothing is added while an event waits. **The slots that pass meanwhile are missed and are not made up**; the
  waiting event is sent as it was made, and the next new slot after it is a new event.
- Room comes when Tasks of the trigger are over, which may need a person: a Task that waits for approval or needs
  attention counts.

A 429 with `retryable: false` (a limit that waiting does not lift, such as a budget) is a refusal like the others. Core
raises no limit.

A change of `token` holds a waiting event like any other (*Held events*), and its text is looked through for credentials
again before each try. To give waiting events up, `POST /triggers/discard` with `"waitingCapacity": true`; without it they
are left.

A Task whose agent ends without a report needs a person's attention and keeps its work folder: later Tasks of the same
folder wait until a person ends it. Meanwhile an interval trigger goes on making Tasks, up to the token's open-Task
limit.

One event is one Run only when the agent reports on its first. An agent that ends without a report is asked once more,
which is a second Run of the same Task.

## State

`GET /triggers` (Core's operator token) returns:

- `triggers`: each with its `problem`, if any;
- `held`: `total`, `byReason`, `byTrigger` and `oldestDetectedAt` of **all** held events, however old;
- `waitingCapacity`: `total`, `byTrigger`, `oldestDetectedAt` and `nextRetryAt` of the events waiting for room;
- `events`: the 200 newest, with `triggerId`, `eventId`, `subject`, `state`, `reason`, `taskId`, `attempts`,
  `detectedAt`, `updatedAt`. Held events may be older than these.

No token and no file content. Names are checked when the answer is made: a string that holds a token of Core, the Task
service or `triggers.json` as they are **now** is `(withheld)`. While `task-service.json` cannot be read, or
`triggers.json` yields no token, every `subject` is withheld, since what would be a credential cannot be told.
When the set of tokens changes, names already stored that hold one are rewritten as well (file names to a hash, subjects
to `(withheld)`). A file name rewritten so stays so also after the token is gone from the set: the file is still known,
and its later events have the subject `(name withheld …)`. Ids of triggers in `held.byTrigger` that hold a token are
shown as `(withheld n)`. The text of a waiting or held request is not rewritten: it stays in the database until it is sent,
rejected or discarded, and SQLite may keep removed bytes in free pages of the file.

The tables `trigger_cursors`, `trigger_gone` and `trigger_events` are in Core's database. The request (with the file's text) is removed
from it once answered; answered events are removed after 30 days. No history of runs is kept here.

Triggers run only where Core's scheduler does: not with `GRIMOIRE_CORE_A2A=0`.
