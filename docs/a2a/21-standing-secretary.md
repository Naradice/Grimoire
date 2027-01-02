# 常設の秘書 AI：登録、操作、仕事の寿命

本人が信頼して登録した秘書 AI が、ローカルの stdio MCP で Grimoire Core に接続し、仕事を頼むための設計。2027-01-02 の本人の設計変更に従い、期限つきの grant（#114、未配備）を置き換えた。

- Core：`core/src/a2a_serve/secretary.rs`、`secretary/http.rs`、`secretary/look.rs`
- stdio MCP：`scripts/secretary-mcp.cjs`
- 本人の登録用：`scripts/secretary.cjs`
- 対象外：remote MCP、OAuth、一時的な外部 Task 依頼。tunnel は、OpenAI の `tunnel-client` を外側で使う手順だけを書く

## 分けた 3 つのこと

| | 決めるもの | 終わり |
|---|---|---|
| アクセス権限：秘書が Core に何を頼めるか | 本人の登録（操作と Project） | 本人が登録を消すまで。期限なし |
| 実行権限：Agent が何で、どの権限で動くか | 役割の設定、Profile、Core の設定 | 秘書と無関係 |
| Task の寿命 | Core。受け付けた時点から Core の仕事 | 完了、失敗、または明示の取消 |

秘書の停止、MCP の切断、token の更新、登録の解除は、どれも Task と Agent を止めない。

## 登録

`POST /a2a/secretaries`（Core の token）に名前と、必要なら制限を渡す。

```json
{ "name": "dot", "access": { "projects": ["p1"], "operations": ["read", "history", "message"] } }
```

- 省いた項目は無制限。操作は `read`（一覧と状態）、`history`（会話）、`message`（既存 thread への送信）、`start`（新しい Agent）、`task`（既存 Agent への Task）、`cancel`、`waiting`（本人待ちの一覧）。
- 名前が身元で、token はそれを示すだけ。token の更新（`POST …/{name}/token`）も、解除後に同じ名前で登録し直すことも、同じ秘書として扱う。前に頼んだ Task と idempotencyKey はそのまま有効。
- 秘書の名前は、解除した後も、一般の外部 client には使えない。続いている仕事を他人に渡さないため。
- 秘書の token で、登録、自分の権限の変更、Core の設定変更はできない。
- 登録、変更、token の更新、解除は監査（`GET …/{name}/audit`）に残り、Inbox で本人に知らせる。どちらにも token は入らない。

## 秘書の操作

`/secretary` 以下。Core の loopback の listener と、外部用の listener（`GRIMOIRE_CORE_A2A_LISTEN`）で同じ契約。将来の remote MCP も、この契約の上に載せる。

| MCP の tool | Core の要求 |
|---|---|
| `describe_access` | `GET /secretary` |
| `list_projects`、`list_roles`、`list_agents` | `GET /secretary/projects`、`/roles`、`/agents` |
| `read_conversation` | `GET /secretary/threads/{id}` |
| `send_message` | `POST /secretary/messages` |
| `start_agent` | `POST /secretary/agents` |
| `create_task` | `POST /secretary/tasks` |
| `list_tasks`、`get_task` | `GET /secretary/tasks`、`/tasks/{id}` |
| `reply_to_task`、`cancel_task` | `POST /secretary/tasks/{id}/messages`、`/cancel` |
| `list_waiting_for_person` | `GET /secretary/waiting` |

- 作る Task は普通の managed task。Agent の起動も既存の経路を通る。秘書専用の provider、model、権限の上限、件数、予算、子の管理は持たない。
- 範囲外のものは「ない」と同じ答え（404 `not_found`）。外部 client 用の Project と、よその Core の Agent は、登録で指定しても届かない。
- 登録は、仕事を確定する取引の中でもう一度読む。解除より前に確定した要求は受付済みとして続き、後の要求は拒否する。
- 同じ idempotencyKey の再送は同じ Task を返す。別の内容なら 409。
- Agent が本人に尋ねている間、秘書は `reply_to_task` で答えられない（`waiting_for_the_person`）。本人の代わりに再開させないため。一覧は見るだけで、承認も回答もできない。
- 取消は、範囲内のどの Task にもできる。効果は本人の取消と同じ。子の Task は止めず、`openBelow` に示す。
- Agent の thread が 2 つ以上あるときは推測しない（`name_a_thread`）。

## 実行権限は Core の設定に従う

- Full Access の Agent を動かせるのは、Core の `allowFullAccess`（設定の「承認なしの委譲を許可する」）が有効なときだけ。秘書だけの例外はなくした。無効なら `full_access_not_allowed` で受付前に断る。
- provider、model、reasoning は、役割に公開された選択肢（`/a2a/roles/{id}/choices`）から選べる。なければ役割の既定。
- 一般の外部 client の制限は変えていない。同じ thread にその client の仕事があれば、回はその制限に従い、秘書には `limitedBy` で見える。

## 維持、変更、削除

| 前の grant の機能 | 扱い |
|---|---|
| client の識別、token の hash 保存、監査、通知 | 維持 |
| 一般の外部 client との分離 | 維持 |
| idempotencyKey による二重起動の防止 | 維持。再登録後も有効にした |
| PM 一覧、Project 一覧 | 変更。Project と操作の任意の制限だけにした |
| 必須の期限、期限前の警告 | 削除 |
| 期限切れ、取消、範囲変更による Task と run の停止、tool key の拒否、後始末の再試行 | 削除（`secretary/cleanup.rs`） |
| `permissionMode` の上限、子孫への伝播、Full Access の例外 | 削除。Core の設定に統合 |
| provider、model の許可表 | 削除。役割の選択肢を使う |
| 同時実行数、1 日の上限、秘書専用の deadline | 削除。Core の共通の仕組みだけを使う |

## Issue #115 の再評価

- **M3**（turn のない間の委任が root の Task になる）：「解除で木ごと止める」要件がなくなったので、その面は不要。ただし、親子関係、深さ、予算が失われるのは Core の欠陥だった。原因は、秘書の Task を、本人の thread に届いた外部 client の Task と同じに扱っていたこと。`lineage.rs` で直し、試験を足した。Task が終わった後に残った process の委任が root になるのは、どの委任 Task でも同じで、ここでは変えていない。
- **I-1**（取消後の配達で、止めた Developer の key が戻る）：解除が Task を止めなくなり、key を拒否する仕組みもなくしたので、要件ごと不要。明示の取消の後に Core が thread を起こし得るのは、どの委任 Task にも共通の動作で、必要なら Core の課題として別に扱う。
- **同じ Windows ユーザーの Full Access は隔離できない**：変わらない。下の限界を参照。

Core に共通で足りないもの（秘書とは別に検討する）：Core 全体の同時実行数の上限、終わった Task の process が後から始める仕事の扱い。

## 前の grant からの移行

Core は起動時に、有効な grant を「解除済み」にし、監査と通知に残す。期限つきの許可を、黙って無期限の登録に変えないため。受付済みの Task は続く。秘書は本人が登録し直す。wordstation の relay（`secretaryCli`、wordstation#69）は前の契約のもので、この版では使えない。

## 受入条件

自動試験は `core/tests/a2a.rs` の「The standing secretary」、`tests/unit/scripts/secretary-mcp.test.cjs`、`scripts/eval/secretary-e2e.mjs`（本物の Core と stdio MCP、模擬 provider）。

| # | 条件 | 確認 |
|---|---|---|
| 1 | stdio MCP で接続 | e2e |
| 2 | Project、Agent、Task の状態を読む | `a_secretary_sees_projects_…`、e2e |
| 3 | Full Access を含む既存 PM に送り、応答を得る | `a_message_to_a_full_access_project_manager_…`、e2e |
| 4 | Core の規則で Developer を起動 | `a_secretary_starts_a_developer_…`、`what_has_full_access_…`、e2e |
| 5 | Task を作り、進捗と結果を得る | `a_task_for_an_agent_there_is_…`、e2e |
| 6 | 切断と再接続で Task が止まらない | e2e（MCP を強制終了） |
| 7 | 解除後の要求を拒否 | `removing_a_secretary_…`、`a_secretary_removed_while_…`、e2e |
| 8 | 解除後も受付済みの Task が続く | `removing_a_secretary_…`、e2e |
| 9 | 明示の取消 | `a_secretary_cancels_…`、`removing_a_secretary_…`（本人の取消）、e2e |
| 10 | 未登録と範囲外を拒否 | `what_the_person_did_not_give_…`、e2e |
| 11 | Core の既存機能に退行なし | Core の全試験を変更前と比較 |
| 12 | 実際の AI client から指示、実行、結果取得 | 本人から「うごいた」との報告（2027-01-02 21:28 JST） |

## 置き場所

- script は、普段使う `next` の checkout から直接動かす。秘書のための worktree や別の clone は要らない。
- `scripts/secretary-mcp.cjs` は Node の標準機能だけで動き、ほかの file も `npm ci` も要らない。`scripts/secretary.cjs` は、隣の `secretary-mcp.cjs` だけを使う。
- token の入る `secretary.json` は checkout の外に置く。checkout を替えても消えない。
- Core は `%LOCALAPPDATA%\Grimoire-ops\bin` へ写した実行ファイルで動く。build の folder は写した後に消せる。
- checkout を、この script の無い branch に切り替えた場合：動作中の MCP server は読込み済みなので、そのまま続く。次に起動し直すと、script が見つからず失敗する。`next` に戻せば直る。Core と受付済みの Task には影響しない。
- `next` を更新したら、client（tunnel なら `tunnel-client run`）を起動し直すと、新しい script になる。

## 用意（すべての client に共通）

PowerShell で行う。動いている Agent は Core の入替えで止まるので、仕事のない時に行う。すでに入れ替えて登録も済んでいれば、次の節へ進む。

1. 普段の checkout で `next` を最新にし、Core を build する。`$repo` は自分の checkout に直す。

   ```powershell
   $repo = "C:\path\to\grimoire"
   git -C $repo switch next
   git -C $repo pull --ff-only
   Push-Location "$repo\core"
   cargo build --release --locked
   Pop-Location
   ```

   Core を起動する script は、`core-launch.json` の `worktree` の folder から動く。それが同じ checkout なら、更新の前に Obsidian と Core を止める。

2. Obsidian を終了し、Core を止め、控えを取ってから実行ファイルを入れ替える。

   ```powershell
   $ops = "$env:LOCALAPPDATA\Grimoire-ops"
   $keep = "$ops\backup-$(Get-Date -Format yyyyMMdd-HHmmss)"
   Get-Process grimoire-core -ErrorAction SilentlyContinue | Where-Object Path -eq "$ops\bin\grimoire-core.exe" | Stop-Process
   Start-Sleep 2
   New-Item -ItemType Directory $keep | Out-Null
   Copy-Item "$ops\db" $keep -Recurse
   Copy-Item "$ops\bin\grimoire-core.exe" $keep
   Copy-Item "$repo\core\target\release\grimoire-core.exe" "$ops\bin\grimoire-core.exe" -Force
   ```

3. Obsidian を開き、Core の起動を待つ。設定の「委譲」で、実行方式を「タスク管理」にする。Full Access の Agent も使うなら「承認なしの委譲を許可する」を有効にする。

4. 秘書を登録する。token は `secretary.json` にだけ書かれる。

   ```powershell
   $vault = (Get-Content "$ops\ops.json" -Raw -Encoding UTF8 | ConvertFrom-Json).vault
   $conn = "$vault\.obsidian\plugins\grimoire\core-connection.json"
   $client = "$env:USERPROFILE\.grimoire-secretary\secretary.json"
   New-Item -ItemType Directory -Force (Split-Path $client) | Out-Null
   node "$repo\scripts\secretary.cjs" register secretary --connection $conn --client $client
   ```

   範囲を絞るなら、`register` に `--projects` と `--operations` を足す。後からは `change` で変える。`change` で省いた項目は無制限になる。

   ```powershell
   node "$repo\scripts\secretary.cjs" change secretary --connection $conn --projects p1,p2 --operations read,history,message,waiting
   ```

   client ごとに別の名前と file で登録すると、監査で区別でき、1 つだけ解除できる。

5. 片付ける。Core は写した実行ファイルで動くので、build の folder は消してよい。次の build は最初からになる。

   ```powershell
   cargo clean --manifest-path "$repo\core\Cargo.toml"
   ```

   前の手順で別の clone や worktree を作っていたら、client の設定と `core-launch.json` がその path を指していないことを確かめてから消す。worktree は `git -C $repo worktree remove <path>`、clone は folder ごと消す。

戻すときは、Obsidian と Core を止め、控えの `db` と `grimoire-core.exe` を両方戻す。控えの後の記録は失われる。

## client ごとのつなぎ方

| client | 方法 | 状態 |
|---|---|---|
| ChatGPT、ChatGPT の Dots | OpenAI の `tunnel-client` 経由 | 下の注意のとおり、Dots は個別には未確認 |
| ローカル LLM | stdio MCP に対応したアプリ | 未確認 |
| Claude Code | stdio MCP を直接 | 未確認 |
| Claude Duet | なし。Phase 2 が要る | 使えない |

本人は 2027-01-02 21:28 JST に「うごいた」と報告した。どの client かは聞いていないので、表には反映していない。

どの client でも、`node` に `secretary-mcp.cjs` と `secretary.json` の絶対 path を順に渡す。path は `/` 区切りで書く。Windows の Node はそのまま読め、`\` を escape と読む設定 file や command の解釈に左右されない。`$repo` は自分の checkout に直す。

```powershell
$repo = "C:\path\to\grimoire"
$mcp = "$repo\scripts\secretary-mcp.cjs".Replace('\', '/')
$client = "$env:USERPROFILE\.grimoire-secretary\secretary.json".Replace('\', '/')
```

### ChatGPT と Dots

Dots は ChatGPT のアカウントに入れた plugin を使う。OpenAI の `tunnel-client` が PC から外へ接続し、stdio の server を ChatGPT につなぐので、port を開ける必要はない。

1. OpenAI の Platform で、Grimoire 用の tunnel を作り、使う ChatGPT の workspace に結び付ける。ほかの MCP server の tunnel とは分ける。
2. 実行用の API key（Tunnels の Read と Use）を設定し、profile を作って動かす。`run` は使う間ずっと開いておく。`<tunnel_…>` は、`<` と `>` ごと自分の tunnel ID に置き換える。

   ```powershell
   $env:CONTROL_PLANE_API_KEY = Read-Host "API key"
   tunnel-client init --sample sample_mcp_stdio_local --profile grimoire --tunnel-id <tunnel_…> --mcp-command "node '$mcp' '$client'"
   tunnel-client doctor --profile grimoire --explain
   tunnel-client run --profile grimoire "--health.listen-addr=127.0.0.1:0"
   ```

   2 回目からは key の設定と `run` だけでよい。script の場所が変わったら、profile の中の path を直して `run` をやり直す。
3. ChatGPT の Plugins で「Add custom MCP server」を選ぶ。Connection は Tunnel、認証は「なし」にし、plugin として作ってから自分のアカウントに入れる。
4. 普通のチャットで「Grimoire の Project を一覧にして」と頼む。通ったら、Dot にも同じことを頼む。

注意：

- OpenAI の Dots の説明は「アカウントに入れて有効にした plugin」を使えるとし、自作の MCP には触れていない。他社の案内には使えたという報告がある。Grimoire との組合せは、本人が Dots で試したと言うまで未確認とする。使える plan や管理者の設定にも左右される。
- 1 回の要求は、tunnel の待ち時間を含めて 120 秒まで。`get_task` の待ちは最長 50 秒で、最後の問合せが応答しなくても、あと 30 秒で失敗として返る。長い Task は、`get_task` を繰り返して待つ。
- 同じ tunnel ID で `tunnel-client` を 2 つ動かさない。stdio では対応していない。
- ChatGPT は、読むだけの tool 以外は既定で実行前に確認する。読むだけの tool には印（`readOnlyHint`）を付けてある。
- **届く人：** 認証は「なし」なので、tunnel を選べる人と、この plugin を使える人は、全員がこの秘書として扱われる。Core からは区別できない。tunnel は自分の workspace だけに結び付け、plugin を共有しない。共有の workspace では、登録を必要な Project と操作に絞る。
- 会話に出た Agent の言葉と Task の内容は、OpenAI に送られる。

### ローカル LLM

model を動かすアプリが stdio MCP に対応していれば使える。Grimoire は model を見ない。多くのアプリは次の形の設定を読む。LM Studio では Program の「Install > Edit mcp.json」（`%USERPROFILE%\.lmstudio\mcp.json`）。

```json
{
  "mcpServers": {
    "grimoire": {
      "command": "node",
      "args": [
        "C:/path/to/grimoire/scripts/secretary-mcp.cjs",
        "C:/Users/<name>/.grimoire-secretary/secretary.json"
      ]
    }
  }
}
```

tool を呼べる model が要る。2 つの path は自分のものに置き換える。client が `node` を見つけられないときは、`command` に `node.exe` の絶対 path を書く。

### Claude Code

```powershell
claude mcp add --scope user grimoire node $mcp $client
```

### Claude Duet

今は使えない。Duet が追加できる MCP は、Anthropic の cloud から届く HTTPS の server で、PC の中の stdio には届かない。足りないのは Phase 2 の部分、つまり HTTP の MCP、その認証（OAuth）、外から届く経路。秘書の操作の契約は同じものを使える。

## 動作の確認

実際の AI を使うので、契約中の plan の使用量を消費する。

- 「Grimoire の Project と Agent を一覧にして」
- 「PM に現状を尋ねて、返事を教えて」
- 「Developer を起動して、README を読んで 3 行で要約させて。結果を待って」
- 実行中に client を終了して開き直し、「さっきの Task はどうなった？」

解除は、長めの仕事を頼んだ直後に次を実行し、仕事が続くことと、秘書の次の要求が断られることを見る。

```powershell
node "$repo\scripts\secretary.cjs" remove secretary --connection $conn
```

## 限界

- 同じ Windows ユーザーで動く Full Access の Agent や秘書は、Core の token と DB を読める。登録も書き換えられる。できるのは監査と通知だけで、DB を直接書き換えられると、それも残らないことがある（本人が了承済みの限界）。
- 秘書の client file は、そのユーザーで読める場所にある。漏れた場合は `renew` で前の token を無効にする。
- plugin が Vault の中だけに置く質問は、Core に届かないので、本人待ちの一覧に出ない。
- PM が `report_task` を使わずに turn を終えると、Task は完了にならず、Core がもう一度起こす。言葉は `read_conversation` で読める。

## 承認の記録

- 2027-01-02 12:41 JST：#114 の無効状態でのコード統合に本人が合意。
- 2027-01-02 17:48 JST：本人がこの設計への変更を指示。「レビューして、問題なければ実装に移ってください」。
- 2027-01-02 20:24 JST：本人が、資格情報の限界を了承して実際の AI で試すと回答。
- 2027-01-02 21:28 JST：本人の「うごいたのでマージして」により、#116 を `next` へマージ。
- 2027-01-02 21:31 JST：本人の指摘により、worktree や別の clone に依存しない手順に変更。
- Core の入替え、登録、`allowFullAccess` の有効化は、本人が自分で行う操作。
- #114 の owner review（M1）と Issue #115 が求めた「credential 保護の方針と、独立した防御検証」には、対応していない。Issue #115 は開いたまま。
