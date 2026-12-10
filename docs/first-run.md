# First setup / 首次配置

[Quick start](../README.md) · [中文入门](../README.zh_CN.md) · [Install dependencies](dependencies.md) · [安装依赖](dependencies.zh_CN.md)

New installations start with an empty channel list and no preset area. The setup wizard writes those records from the choices made there. Existing channels, areas and custom rules are kept.

新安装从空频道表开始，没有预置分区。安装向导按当时的选择写入这些记录。已有频道、分区和自定义规则会保留。

## Login / 登录

Scan the Bilibili QR code with the Bilibili app, then enter your room number in the next step.

使用 Bilibili App 扫码登录，下一步填写直播间号。

## Add channels / 添加频道

In step 3, choose an existing channel or **手动添加频道**. A display name is optional; you can change it later in configuration management.

- **YouTube:** paste a channel homepage, `@handle` or `UC…` channel ID. Click **识别频道** to resolve a homepage or handle.
- **Twitch:** enter the account login name shown in its URL.
- **Niconico:** enter its channel ID or `ch.nicovideo.jp` channel URL. Login settings are described in [Niconico session setup](niconico-session.md).

第 3 步可选择已有频道，也可手动添加。YouTube 支持主页地址或 @handle；Twitch 填写用户名；Niconico 填写频道 ID 或频道主页。频道名称可稍后修改。

### Holodex favourites / Holodex 收藏

Open **从 Holodex 收藏导入**, enter your API key and JWT, then click **登录并加载收藏**. Search and select the channels you want to add. They become choices for the YouTube target. **完成设置** saves your selections and login information; loading the list alone does not save them.

展开「从 Holodex 收藏导入」，填写 API Key 和 JWT，加载后勾选需要的频道。点击「完成设置」才会保存。加载失败或收藏为空时，可重试，也可跳过并手动添加。

![Holodex favourites example](images/holodex-favorites.png)

## Choose what to monitor / 选择是否转播

Choose a target for each platform you want to monitor. **不转播** turns that platform's monitor off and keeps previous channel and quality preferences. Importing favourites does not start monitoring; you can leave all platforms off and enable them later.

为需要的平台选择转播目标，其余保持「不转播」。这会关闭监控，但保留已有频道与画质设置。也可以只导入收藏，稍后再开启转播。「显示卡片」只改变界面，不改变监控状态。

![Setup example](images/setup.png)

## Choose areas / 选择分区

Click **加载官方分区** to choose a Bilibili area by category. The same picker is available in area management, where it fills in the ID and name for you. Existing keywords and aliases are kept.

点击「加载官方分区」后按分类选择。配置管理中的分区选择器也会自动填写 ID 和名称，已有关键词与别名会保留。

![Area picker example](images/area-picker.png)

If loading fails, use an existing local area or enter one manually in area management. A save commits settings, channels and areas together; if it fails, retry after resolving the reported issue.

加载失败时仍可选择本地分区，或在分区管理中手动填写。设置、频道与分区会一起保存；失败时修复提示的问题后重试。

## Panel password / 面板密码

At the end of step 3, **设置面板密码** is optional for localhost use. Enable it and enter a password before allowing remote access. If a password was already set at startup, the wizard keeps it and shows it as configured. **完成设置** saves the new password together with the settings and keeps you signed in.

第 3 步最后的「设置面板密码」默认关闭，本机使用可跳过，远程访问前请先设置。启动时已有密码会显示为已配置并保留；点击「完成设置」时，新密码与设置一起保存，并保持登录。

If the save response is lost, the page checks login and setup status before letting you submit again; sign in if prompted. After setup, **System Settings → 安全** lets you set, change or clear the password without affecting other unsaved settings. Change and clear require the current password; remote listeners cannot clear it. See [remote access and recovery](remote-access.md).

保存响应丢失时，页面先检查登录与配置状态，必要时请登录，再确认是否重试。完成后可在「系统设置 → 安全」设置、更改或清除密码，不影响其他未保存设置；更改和清除均需当前密码，远程监听不能清除。详见[远程访问与密码恢复](remote-access.zh_CN.md)。

## Cookies / Cookie

In platform settings, upload or paste a Netscape `cookies.txt` for YouTube. It is stored encrypted, and yt-dlp updates are saved automatically. The optional browser source reads a browser on the server, not on the computer viewing the page.

在平台设置上传或粘贴 YouTube Cookie，保存后无需保留常驻明文文件。浏览器来源读取的是服务器上的浏览器。

![YouTube Cookie settings](images/youtube-cookies.png)

## Data location / 数据位置

Settings and login information are stored in the `data/` directory beside the executable. Change settings through the Web UI. `BILISTREAM_DATA_DIR` selects another data directory; `BILISTREAM_KEY_FILE` selects a protected key file outside it. Keep the original key when moving an installation: copying the database alone cannot unlock encrypted settings on another computer.

设置与登录信息保存在程序旁的 `data/` 目录中，日常修改通过 Web UI 完成。`BILISTREAM_DATA_DIR` 可指定其他数据目录，`BILISTREAM_KEY_FILE` 可指定目录之外的受限密钥文件。换机时请保留原密钥，单独复制数据库无法在其他电脑解锁加密设置。

## Backups / 备份

Open **System Settings → 数据与备份** to download a password-protected settings backup. Keep its password separately. A new installation can restore it through **已有备份？直接恢复** in the setup wizard. The backup excludes the panel password and browser sessions; the destination keeps its own password settings.

在「系统设置 → 数据与备份」下载受密码保护的设置备份，并另行保管备份密码。新安装可在设置向导中点击「已有备份？直接恢复」。备份不包含面板密码与网页登录会话，恢复目标保留自己的密码设置。

Cluster identity is not included. A restored installation starts outside any cluster with monitoring off; create or join a cluster afterwards. Leave any existing cluster before restoring a settings backup.

备份不包含集群身份。恢复后不属于任何集群，监控保持关闭；之后可重新新建或加入集群。恢复设置备份前，请先退出当前集群。

The downloaded settings backup does not include analytics history or every local asset. For a complete move, stop the application and copy the entire data directory, its key and required local assets together. Keep matching database `-wal` and `-shm` files. To clear analytics history only, stop the application and remove `history.sqlite` and its matching sidecars; keep the other databases and the key.

下载的设置备份不包含统计历史及全部本地资源。完整换机时，停止程序后一起复制整个数据目录、对应密钥和所需本地资源，保留匹配的数据库 `-wal`、`-shm` 文件。只清空统计历史时，停止程序后删除 `history.sqlite` 及其对应旁路文件，保留其他数据库与密钥。

![Encrypted backup settings / 加密备份设置](images/data-backup.png)

## Updating / 更新

Back up your data before replacing the application and follow the release's upgrade instructions. Stop the old process before a normal binary replacement. On supported Linux installations, use the panel's stream-preserving restart when a stream must continue. If the application reports an unsupported data format, follow the release's migration instructions; do not delete data to bypass the error.

替换程序前备份数据，并按发布版本的升级说明操作。常规替换程序前须停止旧进程；支持保流重启的 Linux 安装在需要保持推流时使用面板提供的保流重启。若提示数据格式不受支持，请按发布版本说明迁移，不要删除数据来绕过错误。

The panel updater verifies the package against `SHA256SUMS` from the same official release before installing it. If that file is missing or verification fails, the installed program stays in place. Use a complete release package or follow the manual update instructions for that release.

面板更新器会先用同一官方发布版本中的 `SHA256SUMS` 校验更新包，再开始安装。缺少校验文件或校验失败时，保留当前安装。请使用完整的发布包，或按该版本说明手动更新。

## Next steps / 后续设置

- [Remote access and password](remote-access.md) · [远程访问与密码](remote-access.zh_CN.md)
- [Advanced settings, danmaku and LoL checks](advanced-settings.md) · [高级设置、弹幕与英雄联盟检查](advanced-settings.zh_CN.md)
