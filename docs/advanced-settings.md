# Advanced settings

[Back to the main guide](../README.md) · [中文](advanced-settings.zh_CN.md)

The main guide covers ordinary YouTube/Twitch rebroadcasting. Enable these features as needed.

## Control panel

The YouTube and Twitch cards let you configure title, area, quality, crop and HLS cache by platform. Stream controls include Bilibili start/stop, rebroadcast restart, live bitrate/cache meters, title/area/cover updates and collision avoidance. A Holodex API key adds live and upcoming streams, target switching and suggested areas; optional Holodex login adds favourites.

The priority monitor and multi-server mode are off by default. Display preferences do not change monitor state. Existing configuration keys remain compatible.

## Shared assistant settings in a cluster

Open **通知 → 共用资源** on any node to edit shared AI configuration, model
providers, personas, knowledge, memory and trusted administrators. The page shows
the current saving node; it reads that node's saved version and sends changes
there, then the existing cluster synchronization distributes them. You do not
need to open a different node's management page.

If another page saves first or the saving node changes, your draft remains for
comparison. Use **重新读取核对** before saving again. An uncertain response never
automatically repeats a save. Local galleries, installed resource files and
explicit model tests remain on the node whose page you opened. Upgrade the entry
node and saving node to a version supporting this feature.

### Reply and image routes

Configure reply routes in **模型与判定** and image-planning routes in
**共用资源 → 插件与角色资料 → 图片生成**.
Each group accepts up to eight saved provider/model pairs. Move rows to set priority;
eligible failures advance to the next row and success stops the sequence. Missing
keys or deleted models remain visible as unavailable. An empty reply group stops
model replies; an empty planner group affects image generation only. Image View
keeps its separate selection.

**图片生成** is off by default. Select a provider supporting the OpenAI-compatible
Images API, enter its image model, and configure the planner group. The image model
is independent of the text model catalogue; for example, relay URL
`https://api.api.example.invalid` and model `example-image-model` use that provider's saved
key. The per-group hourly limit defaults to three and allows 1–30. Admission counts
before planning, including incomplete plans and timeouts. Planning can fall back
within its group; image generation sends one request without automatic retry.

In a QQ group with assistant conversation enabled, mention the bot with an explicit
request such as **生图……** or **改图……**. Attach or quote an image, or ask for a
maintained character design. Planning uses the current persona, character profiles,
permitted memory and knowledge to choose text generation or references, and asks
for clarification when needed. Enabled read-only search tools can help. The result
returns to the same group.

The bot administrator bound in WebUI can quote the generated image's original
message and send **把这张图加入表情包** to adopt it for that group immediately, with
no second WebUI review. The sender ID must exactly match the current bot-admin
binding; QQ group-admin status alone does not grant permission. Existing group
sticker rules still determine use in replies. Unadopted records last at most
24 hours. After a saving-node change, images whose original receipts are absent
cannot be adopted by quoting them.

The saving node retains up to eight generation records per group and 64 overall
within the 24-hour window, with at most 32 MiB of image data. At capacity it reports
that the record cannot be saved and makes no planner or image-model request.
This storage limit is independent of the hourly quota.

### Plugins and editable character designs

Open **通知 → 共用资源 → 插件与角色资料**, then choose
**已安装 / 已保存作品 / 添加插件** for the task. Installed cards offer direct enable/disable actions;
opening configuration or content replaces the list, and returning preserves filters,
appearance drafts and artwork selections. The page shows the current saving node,
publication state and member readiness. Initializing plugin management preserves
existing image settings and activation; cluster members must be upgraded and
synchronized first. Image generation is supplied with the program and needs no
download. Its activation and settings save independently; disabling stops new and
in-flight work, while resetting settings preserves quota usage and generation records.

The optional **蓝色大肥鱼角色资料** ZIP provides24 concrete character candidates and
the complete public artwork catalogue. Choose **查看内容**, then switch between
**角色资料 / 作品库 / 当前外观草稿**. Search/filter by character, type, author or keyword
and select across pages. Browsing, saving artworks, adopting profiles, authorizing
references and importing stickers are separate actions. **已保存作品** stores artwork
metadata; original images need a separate Gallery import or reference binding.
Its empty state offers **浏览来源作品** to return to the catalogue.

To use an artwork in chat, select it in the catalogue or **已保存作品**, choose
**导入到表情图库**, select the displayed saving node's pack and category, then choose
**确认导入到表情图库**. If no destination exists, use its management link to create a
pack and category on that node, then **重新读取目标**. The source must remain installed
and enabled; unavailable imports show the specific reason. Afterwards, save chat
pack selection under that node's **图库与素材 → 使用规则**. The Gallery shortcut starts
with DeepSeek memes and allows other characters.

Plugin, appearance and saved-artwork metadata synchronize between members. Gallery
packs, image files and usage rules belong to each node. Import destinations come
from the current saving node; a pack created on another node does not automatically
become an import target. A replacement writer reports missing material and offers
explicit recovery. **图库 / 待审图片 / 资源广场 / 使用规则 / 自动收集 / B站房间表情**
separate Gallery tasks. Switching the browsing pack leaves chat usage rules intact;
automatic collection settings save with common AI settings.

The appearance editor supports versions, an independent default, full descriptions
and ordered reference purposes. Bind images from artworks, Gallery or uploads.
Adding a reference from **已保存作品** returns to the existing appearance draft;
**保存外观版本** commits it separately. Generation preserves the saved description
and combines it with the current scene, action and layout. An identity turnaround reference does not request three adjacent
figures; an explicit turnaround request does. Preview the combined text before
saving or generating.

Disabling a source stops its managed roles, references and stickers. Uninstall
offers per-item keep-as-independent or deletion with dependency details; source
updates do not overwrite user edits. Kept artworks remain under **已保存作品**.
Unknown imports use the original result lookup: committed metadata with missing
local images can be recovered explicitly; an uncommitted staged image can be
cancelled. There is no fabricated default public marketplace URL. Import a ZIP or
use a real HTTPS package/index address; see the [optional package guide](../plugin-packs/bluedafeiyu-characters/README.md).

## Learning, memory and knowledge documents

### Character profiles and associations

Under **通知 → 共用资源 → 人格与表达**, choose **浏览角色资料** to search
names, aliases or stable character IDs. Short catalogue rows lead to individual
details with expandable sources and appearance variants. Choosing a character
changes a draft; **保存人格关联** saves the bot's character association, while
**保存素材人物** labels the people, positions and actions in one image. Image
dialogue, clothes and interactions do not become the bot's identity or real experiences.

Before editing profiles for the first time, activate knowledge management, then
preview and initialize the original nine profiles. All cluster members must be
upgraded and synchronized. Initialization preserves existing profiles and choices;
afterwards profiles can be added, edited, disabled or deleted. Restarting does not
restore deleted profiles. Existing references show unavailable content and can be
explicitly replaced, disabled or removed. Keep drafts and reread the saved result
when an operation is uncertain or publication remains pending.

The character association editor can upload a reference image, then separately save
its depicted characters, appearance label and source note. Open the panel through
HTTPS or localhost and select a PNG, JPEG, GIF or WebP up to approximately 3 MiB.
Original bytes are stored on the displayed saving node and read on demand by the
processing node. Uploading does not save an association or enable the image as a
reply sticker. Unlink active character references before deleting their image;
removing an association preserves the original. Use **重新读取上传结果** to resolve
an uncertain upload without repeating it.

### Current content and review

Use **通知 → 内容与记忆** to search current content by scope, type, status
and keyword. Event memories, member notes, knowledge, terminology and expression
samples serve different purposes. Each detail view shows eligibility, sources,
validity and where the assistant uses it. QQ and Bilibili open the same content;
there is no manual move into long-term memory. Configured streamer names and
aliases help identify existing information, but do not establish public facts.

**学习与审查** separates pending review, change history and execution batches.
Clearing change history preserves current content, supporting evidence and token
usage. Changes created after the cleanup preview remain. Editing, disabling,
deleting current content and reverting a change have distinct effects described
in their confirmation views. A cleared change cannot be reverted; its current
content remains editable.

Select eligible public knowledge or terminology and choose **整理为资料** to
review suggested destinations, edit a compact draft and inspect the document
diff. This step makes no model request and preserves unrelated authored text.
Invalid sources remove affected derived sections from assistant use while other
authored sections remain available. Exporting a knowledge pack is a separate
download action. It neither installs nor uploads the pack, and cannot recall
copies already downloaded elsewhere.

There is no universal automatic forgetting policy. Age affects event-memory
ranking; other content depends on its validity period, status and sources. The
detail view describes its retention rules. Upgrade every cluster member and
activate knowledge management before using the new deletion, history cleanup
and publication controls.

## Command-line options

Launch the console Web UI or system tray, or change an individual setting:

```bash
./bilistream --webui
./bilistream --tray
./bilistream --port 3150
./bilistream --bind 127.0.0.1
./bilistream --ffmpeg-log-level error
```

The tray is the default on Windows; the console Web UI is the default on Linux/macOS. These commands use `./bilistream`; on Windows use `bilistream.exe` instead.

| Option | Environment variable | Purpose |
| --- | --- | --- |
| `--bind ADDR` | `BILISTREAM_BIND` | Admin listen address; default `127.0.0.1`. |
| `-p`, `--port PORT` | `BILISTREAM_PORT` | Admin port; default `3150`. |
| `--password PASSWORD`, `--password-file PATH` | `BILISTREAM_PASSWORD` | Initial password import only; saved or explicitly cleared state takes precedence. See [remote access and password](remote-access.md). |
| `--ffmpeg-log-level LEVEL` | `BILISTREAM_FFMPEG_LOG_LEVEL` | `error`, `info` or `debug`; default `error`. |
| `--reset-panel-password` | — | Clear the panel password offline with the service stopped, then exit; see [recovery](remote-access.md#forgotten-password). |
| `--export-legacy DIR` | — | Export plaintext for an older binary and exit; see [downgrade](data-and-upgrades.md#downgrade). |
| `-h`, `--help` / `-V`, `--version` | — | Print help or version and exit. |
| — | `BILISTREAM_DATA_DIR`, `BILISTREAM_KEY_FILE` | Data directory and protected key location; see [data and backups](data-and-upgrades.md). |

## Priority channel

**Priority channel:** an optional card for preferred YouTube/Twitch channels. Basic Settings → **显示优先频道** only shows/hides the card. Its monitor switch enables priority selection; **自动重启流** allows an active rebroadcast to switch when the priority channel becomes playable. Hiding the card does not stop its monitor.

1. In System Settings → Basic Settings, enable **显示优先频道** and save.
2. Choose the channel and default area on its dashboard card, then enable its monitor.
3. Enable **自动重启流** if it should interrupt another rebroadcast after priority playback is confirmed.

Visibility and monitoring are independent. Hiding the card preserves an enabled monitor; turn off the card's monitor switch to stop priority scheduling.

Automatic selection checks playable, permitted sources in this order: **priority channel → Niconico → YouTube → Twitch**. When both priority platforms are live, YouTube wins. Priority playback leaves the saved YouTube/Twitch targets and areas intact, so they remain available afterward. A `%转播%` danmaku command updates the named platform's target; the next selection still follows this order. Logs show the command outcome and the source actually selected.

A Bilibili warning, cut or timed room lock temporarily holds the affected channel, including a priority channel. Changing another target or starting an ffmpeg process keeps that hold. It clears when another channel starts pushing successfully, the source is confirmed offline, or the same source starts a new YouTube video/Twitch stream with a new ID. A changed title, scheduled video, unknown ID or failed check keeps the hold.

You can also clear the hold with **重启流**, a bilistream process restart, or **解除临时跳过** on the YouTube / Twitch / Niconico / priority card that is actually held. A `%转播%` command for the held channel does not clear it; the room reply asks the viewer to switch to another channel. The card action clears the hold without stopping the current stream; an enabled **自动重启流** can then switch back to a playable priority channel. A timed room lock still waits until its unlock time.

## Warning/cut exemption and automatic stop

**违规后可续播** (System Settings → Basic Settings) skips bilistream's temporary hold after a Bilibili warning/cut for the channels and reasons you allow. The stop itself still happens: bilistream closes the room, records the warning, and the next monitor poll may start live again. Defaults keep the old behaviour (no exempt channel).

- **Low risk · 挂机/录播等消极直播** — **应用到全部频道** switches this class on for every monitored channel; no channel list is needed. Off by default.
- **Medium/high risk** — tick the reason and add channels under **中高风险 · 指定频道**. The class comes from the cleaned 违规原因; a reason matching several classes releases only when every class is ticked.
- Unknown reasons, a warning without a reason, an unpaired mask and a timed room lock (`ROOM_LOCK`) are never exempt. The immediate stop, banned keywords and the monitor shutdown on a start restriction are unchanged.
- At most one automatic restart per channel and episode, then a 30-minute cooldown; a second warning/cut inside that window holds as usual. Since repeated violations can get the room closed, keep the list narrow. This record is shared in the cluster heartbeat, so a failover node makes the same call.
- The 警告/切断 danmaku says 「稍后自动恢复」 when the hold was released, and 「暂停转播 {channel}，请换台」 when it stays.

**源结束后自动停播** (Basic Settings) closes the Bilibili room when the relayed source ends while the room is still live — a silent room is what Bilibili later flags as 挂机/录播. On by default.

- **满该时长立即停播 (小时)** (default 3, 1–168): a room that has been live at least that long stops immediately after the 结束弹幕.
- A shorter session waits one monitor interval first, so a brief source hiccup does not cost the room; if no new source appears, the room is then closed.
- The QQ 下播 notice reads 结束原因：源直播结束后自动停播. Turning the switch off keeps the room live after the source ends (older behaviour); Bilibili may then flag it as 挂机 later.

## YouTube discovery settings

| Setting/source | Purpose |
| --- | --- |
| YouTube Data API keys | Confirm live/upcoming status and fund uploads-playlist polling. Multiple keys from different Google projects can provide separate quotas. |
| **YouTube RSS** in Basic Settings | Read channel feeds; on by default. Turning it off leaves WebSub and budgeted uploads-playlist discovery running. |
| WebSub callback URL and port | Receive push hints. Works on a standalone server; requires a YouTube key and a reachable callback. Empty URL disables it. |
| Holodex API key | Supplement the list with metadata, categories, schedules and external streams. Optional Holodex login enables favourites. |
| **yt-dlp 兜底** in Basic Settings | Probe YouTube directly every monitor cycle. With it off, index mode still has a periodic yt-dlp safety probe. |

RSS/WebSub discover video IDs; neither proves that a stream is playable. The Data API classifies them, and playback still needs a usable stream URL. Failed/disabled RSS falls back to uploads polling within the available budget. WebSub failure restores normal polling speed. See [discovery and fallback details](youtube-discovery.md) and [WebSub tunnel setup](websub-tunnel.md).

In a cluster with a usable shared index, the **YouTube index node** handles discovery. Set its keys, RSS and callback there. The **active restream node** may be a different machine. These names describe separate responsibilities.

## Assistant stream queries and opening notices

The QQ and Bilibili room assistants can look up live status, upcoming streams, titles and premiere markers from **直播与预告** when they need more context. With a Holodex API key, they can also request recent records using names or aliases saved in channel management. Results depend on the configured roster, cached data and Holodex coverage; missing records do not establish that someone has not streamed recently.

After configuring a danmaku account in **B站直播间助手**, the enabled QQ group watch list also supplies mechanical opening notices for the room. The active restream node sends one message per opening, uses YT/TW/NC labels and truncates the title to the account's danmaku allowance. It generates no AI caption and does not wait for QQ delivery. Notices work independently of the room-chat switch; account and node readiness appear in the assistant panel. Upgrade every potential active restream node to a version supporting this feature.

**观看直播画面** is off by default. When enabled, the assistant can use a few recent frames from the current relayed source in relevant danmaku replies. This requires an HLS-cached relay and either a vision-capable reply model or an available Image View model. The panel shows frame readiness and the age of the latest sample. Text chat remains available when the cache or visual model is unavailable.

Sampling runs about once every 15 seconds and keeps up to four frames for 60 seconds. Sampling itself makes no model requests and sends no messages. When a reply needs visual context, a vision-capable reply model reads the frames directly; a text reply model can use one Image View observation. Frames come from the relay cache and may precede viewer playback. Brief actions can fall between samples, and audio is not analyzed. Ordinary QQ chat does not use these live frames; QQ **查询** still returns stream status and listing cards.

The restream and chat roles may run on different cluster nodes; frames travel over the existing peer connection. Upgrade the relevant nodes before enabling the feature. This version changes the stream-preserving restart handoff format, so upgrading across the older format requires an ordinary restart.

## Analytics history

Open **统计** to review relay sessions, reconnects, quality and audience curves, cluster changes, and QQ delivery attempts. Select a session for its details or choose a node to narrow a cluster view. Bilibili totals are best effort; unavailable values appear as `--`.

History settings are local to each server. Advanced clients can read them through authenticated `GET /api/config` and save a partial `history` object through `POST /api/config`. The panel has no dedicated history-settings form yet. Changing `enabled` takes effect after restarting bilistream; sampling and retention changes apply while it runs.

| Key under `history` | Default | Purpose |
| --- | --- | --- |
| `enabled` | `true` | Record new history after the next process start. Existing history remains available for reads. |
| `sample_secs` | `10` | Stream-quality sample interval, 5–60 seconds. |
| `bili_sample_secs` | `5` | Minimum interval for each Bilibili audience counter, 5–60 seconds. |
| `bili_stop_summary` | `true` | Fetch available Bilibili totals after the broadcast ends. |
| `retention.raw_days` | `7` | Fixed raw-sample retention. |
| `retention.rollup_days` | `730` | Fixed aggregate retention: 1 minute through day 30, 5 minutes through day 90, 15 minutes through day 365, then 1 hour. |
| `retention.event_days` | `730` | Exact event, session, notification and AI-attempt retention, 730–3650 days. |
| `retention.event_rows` | `200000` | Accepted from existing configurations but ignored; row counts no longer shorten retention. |
| `retention.max_mb` | `512` | History storage budget in MiB, 16–65536. |

The recorder protects the two-year window while older saved settings await their next normal configuration update. The statistics page distinguishes the effective policy from actual recorded coverage. It cannot recover previously deleted records. If the storage budget is exhausted, recording pauses and reports gaps while existing history stays readable; increase the budget or free disk space to resume. Check [data and backups](data-and-upgrades.md#analytics-history) before clearing history or moving a server.

## Public status page

One computer or server is enough. In **System Settings → 公开状态页**, select **本机** and save; leave multi-server mode off. The default viewer URL is `http://127.0.0.1:23234`. [Single-server setup and sharing](public-status.md).

## Multi-server mode

**Optional multi-server mode:** active/standby control, health checks, configuration sync and automatic failover. The public status page runs on a selected server, with a separate listener.

- Off by default; a single server needs no cluster setting.
- The active restream server publishes; standby servers wait for handoff. Automatic failover relies on heartbeats, majority agreement and source-shutdown checks, and remains fenced when safe takeover cannot be confirmed.
- Select the public-status server, separate listener port and public URL. The viewer listener does not expose admin routes.
- A public-status server with usable YouTube keys also acts as the YouTube index server; it may differ from the active restream server.
- Keys, RSS, WebSub callback and card visibility are server-local settings. In shared-index mode configure discovery on the index server.

See [discovery fallbacks](youtube-discovery.md) and [WebSub tunnel setup](websub-tunnel.md).

### Before you start

- Set a panel password on every server in **System Settings → 安全**; headless servers can use initial bootstrap from the [remote-access guide](remote-access.md). Adding a server checks that server’s panel password, so cluster setup stays disabled until a password exists. Passwords can differ between servers.
- Each server needs an admin address the others can reach: HTTPS with a valid certificate (for example through a reverse proxy or tunnel service), or a literal loopback address such as `http://127.0.0.1:8443` for an authenticated tunnel you run yourself. Plain LAN/VPN HTTP, self-signed certificates and redirects are rejected.

### Create a cluster and add servers

1. On the first server, open **System Settings → 集群节点**, fill in **本节点** (ID, name, address, priority) and click **新建集群**. It becomes the only member.
2. On each server to be added, fill in its **本节点** fields and click **准备加入**. This stops its restreaming until it has been added. The server stays paused until the addition completes or is cancelled; the reservation does not expire on its own.
3. On any server already in the cluster, enter the new server’s address and panel password under **添加节点**. The password is sent once to that server and never stored.

Every member’s panel has the same controls: add a server, remove one, edit a server’s name, address or priority, and change the public-status server (**更改运行位置**). There is no manager server. A server’s node ID and identity cannot change; remove it and add it again instead. Changes take effect immediately and do not touch unsaved settings on the page.

![Multi-server membership with simulated data](images/cluster-membership.png)

### Maintenance rules

- Each change pauses restreaming on every server until it completes. All servers that remain in the cluster must be online, and a majority of the previous members must confirm. For example, two online servers of three can remove an offline standby, but an isolated server of a two-server cluster cannot remove the other.
- Removing the active server first stops its restreaming and confirms it has stopped. Removing the public-status server asks for a replacement, or for the page to be turned off. A removed server loses access on every remaining server even if it is offline. When it is reachable, it turns all of its monitors off and does not resume restreaming on its own.
- A server that still shows **已加入集群** can press **退出集群** after the others have already removed it. The button asks for confirmation, then asks every other server in its member list whether this exact identity is still a member. It turns monitors off and leaves only when each of them returns a signed confirmation that the identity is gone. Channels, credentials and the panel password stay. If any server still accepts the identity, nothing changes; use **移除** instead. If any server does not answer, or the reply fails a clock, signature or revision check and is not that confirmation, nothing changes and the panel names that server. A network partition is not removal. The button stays unavailable while a membership change is in progress. Afterwards, use **准备加入** here and **添加节点** on a remaining server. The same node ID may be used; joining creates a new identity.
- The panel shows the current step and the servers that still need to answer. If the page reloads or a reply is lost, it continues the same change; use **重试** instead of starting a new one. A new change can start only after the previous one has reached every server.
- The server where a change started coordinates it. If that server goes offline, the change stays pending and the other servers stay paused until it returns. Do not remove it or rebuild the cluster to get past the pending change.

## Niconico Live

Configure the Niconico channel and install streamlink, then enter its `user_session` value in System Settings. A full cookie export is unnecessary; legacy Netscape paths remain supported. Daily checks report validity without renewing the session, and distinguish network uncertainty from invalid credentials. [Session checks](niconico-session.md).

Basic Settings has independent Twitch, Niconico and priority-card visibility switches. Hiding a card leaves monitoring unchanged. The multi-server dashboard card is hidden until this server is in a cluster. Niconico uses piped ingest; priority channels currently support YouTube/Twitch.

## Danmaku, area rules and LoL checks

Danmaku target changes use channel names saved in channel management, for example:

```text
%转播%YT%示例频道1%英雄联盟
%转播%TW%示例频道1%无畏契约
%查询
```

Area keyword rules may adjust the requested area. LoL player-name checking requires a Riot key; `lol_monitor_interval` is in minutes. Player-name filter keywords appear below the Riot API Key when LoL player ID monitoring is enabled.

## Settings preview

![Advanced settings with simulated data](images/settings.png)

Rendered from the real UI using simulated data.

## Restart the program while retaining the stream

On the Linux standard build, **Restart node program** and automatic updates use the same restart flow. While a stream is established, its existing FFmpeg processes, cache and input connections continue running and the replacement program takes control. **Restart stream**, Stop, Ctrl-C and SIGTERM still stop the existing media processes.

The program checks whether the candidate supports adoption before restarting. Source changes, prebuffering or missing cluster execution authority can refuse the request while the current program keeps running. An accepted request is not completion: the panel waits for the replacement program to report completed adoption. If startup fails or adoption exceeds the remaining safety deadline, a temporary guardian stops the retained media and the cluster follows its existing failover rules.

The first upgrade from a build without this capability still needs one ordinary restart. Use the panel's program-restart action afterward; sending SIGTERM manually does not preserve streaming. Windows, macOS and desktop builds retain their existing restart behavior and may interrupt the stream.
