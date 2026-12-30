sftp-a-filename-is-not-valid-utf-8 = 文件名不是有效的 UTF-8。

sftp-a-transfer-destination-changed-type-refresh-and-try-again = 传输目标的类型已变化，请刷新后重试。

sftp-a-transfer-source-changed-type-restart-the-transfer = 传输源的类型已变化，请重新传输。

sftp-additional-item-count = { "\u000A" }以及另外 { $count } 项

sftp-collapse-transfers = 收起传输列表
sftp-expand-transfers = 展开传输列表
sftp-queue = 传输中
sftp-history = 历史
sftp-show-upload = 在远程文件夹中显示
sftp-dismiss-failure = 移除失败记录
sftp-retry-failed = 重试失败项
sftp-cancel-all = 全部取消
sftp-keep-transferring = 继续传输
sftp-cancel-batch-confirmation = 确定取消全部 { $count } 项未完成的传输吗？已传完的文件会保留。
sftp-retry-overwrite = 将按原设置重试 { $count } 项传输，可能覆盖已有文件。
sftp-queue-full = 这批文件未加入队列。队列上限为 { $limit } 项，请等待传输完成或处理失败项后重新选择。

sftp-could-not-create-folder-error = 新建文件夹失败：{ $error }

sftp-copy-remote-path = 复制远程路径
sftp-multiline-path = 路径中含有换行符，请单独复制。剪贴板内容未变。
sftp-upload-into-folder = 上传到此文件夹

sftp-could-not-read-directory-error = 读取目录失败：{ $error }

sftp-previous-directory-unavailable = 无法重新打开上次浏览的目录（{ $path }）。
sftp-terminal-directory-unavailable = SFTP 无法打开终端当前目录（{ $path }）。
sftp-skipped-missing-folders = 已跳过历史记录中不存在的目录。
sftp-entry-not-found = 当前目录中找不到“{ $name }”。
sftp-invalid-input = 请输入不含制表符、换行符等控制字符的名称或路径。

sftp-could-not-rename-item-error = 重命名失败：{ $error }

sftp-delete-selected-confirmation = 删除选中的 { $count } 项？

sftp-directory-transfers-do-not-follow-symbolic-links-or-special-files = 目录传输不跟随符号链接，也不传输特殊文件。

sftp-edit-remote-path = 编辑远程路径（Ctrl+L）
sftp-back = 后退（Alt+←）
sftp-forward = 前进（Alt+→）

sftp-file-list-help = 双击文件下载，双击文件夹进入 · 输入文件名定位 · Ctrl/Shift 多选

sftp-conflict = 同名冲突
sftp-review-conflict = 处理冲突
sftp-keep-both = 保留两者
sftp-merge = 合并
sftp-apply-batch = 应用于本批次同类冲突
sftp-conflict-upload = 远程已有同名项
sftp-conflict-download = 本机已有同名项
sftp-conflict-incoming = 传入
sftp-conflict-existing = 已有

sftp-failed-transfer-count = { $count } 项失败
sftp-transfer-failed = 失败
sftp-finishing = 正在收尾
sftp-remaining = { $percent } · 剩余 { $size }

sftp-failed-error = 失败：{ $error }

sftp-file-manager-dialog = SFTP 文件管理…

sftp-finish-editing-before-changing-folders = 请先完成名称输入，再切换目录。

sftp-modified = 修改时间

sftp-names-more-this-cannot-be-undone-only-files-and-empty =
    远程目录：{ $directory }
    { $names }{ $more }

    此操作无法撤销。仅删除文件和空文件夹，不会递归删除非空文件夹。

sftp-only-regular-files-can-be-downloaded = 只能下载普通文件

sftp-overwrite = 覆盖

sftp-overwrite-existing-local-file = 替换已有的本机文件？

sftp-overwrite-cannot-replace-folders-symbolic-links-or-special-files = 仅可覆盖普通文件。

sftp-remote-files-session = 远端文件 · { $session }

sftp-restart-transfer = 重新传输

sftp-resume-interrupted-transfer = 继续未完成的传输

sftp-select-at-most-limit-files-at-a-time-download-larger = 每次最多选择 { $limit } 个文件，请分批下载。

sftp-select-at-most-limit-files-at-a-time-upload-larger = 每次最多选择 { $limit } 个文件，请分批上传。

sftp-select-files-or-folders-to-upload = 选择要上传的文件或目录

sftp-selected-item-count = { $count } 项 · 已选择 { $selected } 项

sftp-session-transfer-count = { $session } · { $count } 项传输

sftp-skip = 跳过

sftp-some-items-could-not-be-deleted-errors =
    部分项目未删除：
    { $errors }

sftp-the-directory-tree-exceeds-the-transfer-limit-10-000-entries = 目录超过传输限制（10,000 个条目或 64 层）。

sftp-the-partial-file-is-longer-than-its-source-restart-the = 未完成文件比源文件更大，请重新传输。

sftp-the-partial-upload-changed-on-the-server-restart-the-transfer = 服务器上的未完成文件已变化，请重新传输。

sftp-the-remote-file-changed-while-downloading-restart-the-transfer = 下载期间远程文件发生变化，请重新传输。

sftp-the-server-returned-an-invalid-rename-response = 服务器返回了无效的重命名响应。

sftp-the-source-changed-or-cannot-be-verified-restart-the-transfer = 源文件已变化或无法验证，请重新传输。

sftp-the-source-changed-since-the-interrupted-transfer-restart-the-transfer = 传输中断后源文件已变化，请重新传输。

sftp-the-source-changed-while-it-was-being-uploaded-restart-the = 上传期间源文件发生变化，请重新传输。

sftp-the-transfer-contains-too-many-long-filenames = 传输包含过多长文件名。

sftp-this-server-does-not-support-atomic-overwrite-choose-rename-instead = 服务器不支持原子覆盖，请选择重命名。

sftp-too-many-conflicting-filenames-choose-another-destination = 同名文件过多，请选择其他目标。

sftp-transfer-item-count = 传输任务 · { $count } 项

sftp-skipped = 已跳过

sftp-transfer-counts = 已传 { $files } 个文件，跳过 { $skipped } 项

sftp-latest-batch = 最近一批 · { $result }
sftp-waiting-for-directory = 停止跟随终端目录（正在等待终端报告目录）

sftp-local-name = 本地名称
sftp-local-name-required = 需要本地名称
sftp-name-download = 改名后下载
sftp-invalid-local-name = 请输入此计算机支持的文件名。
sftp-local-path = 本地路径
