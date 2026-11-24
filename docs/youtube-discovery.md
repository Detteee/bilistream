# YouTube discovery and fallback / YouTube 发现与回退

## Single server / 单机

Keep multi-server mode off. Configure a YouTube Data API key for confirmed live/upcoming discovery. RSS is on by default; WebSub is optional and needs only a reachable callback URL, its listener port and the key. A public status page is not required.

基础设置的 **YouTube RSS** 只控制频道 RSS 请求。关闭后仍处理 WebSub，并在配额允许时用上传列表兜底。**显示优先频道** 只控制界面，不是监控开关；需要停止优先监控时使用卡片里的开关。

| Condition | Behavior |
| --- | --- |
| RSS enabled | Read feeds approximately every 3 minutes, respecting per-feed backoff and outages. |
| RSS off | No feed requests. Uploads polling remains eligible within budget; WebSub classification continues. UI says 已关闭. |
| RSS rate limited/down | Backoff or rotate outage probes. Uploads polling covers the gap. UI reports failure, separately from manual off. |
| WebSub healthy | Slow roster uploads polling by half; target cadence is retained. |
| WebSub missing, failed or silent | Normal budgeted uploads cadence; enabled RSS remains available. |
| No callback or no YouTube key | No active WebSub subscriptions. A missing key also disables local discovery classification; Holodex can still supply metadata. |
| No usable quota | API calls obey the exhausted/rejected key state and reserved budget. Direct source checks and configured Holodex remain separate paths. |
| yt-dlp 兜底 on | Direct YouTube checks each monitor cycle. Off uses the index when available, with a periodic safety probe. |

RSS and WebSub find potential streams; the YouTube Data API checks their live status. Automatic priority switching waits until the stream is playable.

Each usable key has a 9,000-unit application budget per Pacific day. Protected work and target checks reserve quota before roster polling. Polling cadence also adapts to learned go-live hours and remaining quota. RSS has no API request quota cost, but confirming discovered IDs does.

## Multiple streams / 同频道多路直播

在管理端 **直播与预告** 选择某张 YouTube 卡片时，转播目标会指定该视频；
裁剪也使用同一路。设置目标不会自动中断正在推流的会话，需要立即换路时，
设置后使用 **重启流**。

所选视频结束或暂不可用时，不会悄悄改播该频道的另一视频。重新在频道编辑器
选择频道，或发送 YouTube 频道转播请求，可恢复频道自动选择。索引可用时，
自动选择优先已知开播时间较早的一路，同时间按视频 ID 稳定排序；它不按标题
猜测哪一路是正赛或 watchparty。既有优先频道与平台排序仍适用。

## Shared index / 多节点共享索引

When the cluster has a selected public-status node with usable keys, that node supplies the YouTube index. Other nodes fetch its answers instead of making duplicate discovery calls. Configure RSS, keys and WebSub on the index node; these settings are node-local.

Only the selected index node subscribes to WebSub. Check its callback address and listener port if subscriptions fail.

When the index is stale, unavailable or cannot spend keys, nodes fall back to local answers using their own configuration. Clustered fallback nodes remain unsubscribed to WebSub to avoid duplicate push confirmation costs; RSS/uploads/Holodex cover the gap. With the cluster disabled, WebSub works locally again. With no selected public-status node, each node answers locally and clustered WebSub remains off under this policy.

Turning WebSub off retires subscriptions and keeps the callback available for unsubscribe verification for up to 10 minutes. See [tunnel setup](websub-tunnel.md). Use the tunnel guide to check that the public callback is reachable.
