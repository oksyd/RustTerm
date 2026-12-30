sftp-a-filename-is-not-valid-utf-8 = A filename is not valid UTF-8.

sftp-a-transfer-destination-changed-type-refresh-and-try-again = A transfer destination changed type. Refresh and try again.

sftp-a-transfer-source-changed-type-restart-the-transfer = A transfer source changed type. Restart the transfer.

sftp-additional-item-count =
    { $count ->
        [one] { "\u000A" }and { $count } more item
       *[other] { "\u000A" }and { $count } more items
    }

sftp-collapse-transfers = Collapse transfer list
sftp-expand-transfers = Expand transfer list
sftp-queue = Transfers
sftp-history = History
sftp-show-upload = Show in remote folder
sftp-dismiss-failure = Dismiss failed transfer
sftp-retry-failed = Retry failed transfers
sftp-cancel-all = Cancel all
sftp-keep-transferring = Keep transferring
sftp-cancel-batch-confirmation = Cancel all { $count } unfinished transfers? Completed files will be kept.
sftp-retry-overwrite =
    { $count ->
        [one] Retrying this transfer may overwrite existing files.
       *[other] Retrying these { $count } transfers may overwrite existing files.
    }
sftp-queue-full = Could not add this batch. The queue holds up to { $limit } items. Wait for space or resolve failed transfers, then select the files again.

sftp-could-not-create-folder-error = Could not create folder: { $error }

sftp-copy-remote-path = Copy remote path
sftp-multiline-path = Paths with line breaks must be copied individually. The clipboard is unchanged.
sftp-upload-into-folder = Upload to this folder

sftp-could-not-read-directory-error = Could not read directory: { $error }

sftp-previous-directory-unavailable = Could not reopen the previous directory ({ $path }).
sftp-terminal-directory-unavailable = Could not open the terminal directory ({ $path }) over SFTP.
sftp-skipped-missing-folders = Skipped missing folders in history.
sftp-entry-not-found = Could not find “{ $name }” in this folder.
sftp-invalid-input = Enter a name or path without control characters.

sftp-could-not-rename-item-error = Could not rename item: { $error }

sftp-delete-selected-confirmation =
    { $count ->
        [one] Delete { $count } selected item?
       *[other] Delete { $count } selected items?
    }

sftp-directory-transfers-do-not-follow-symbolic-links-or-special-files = Directory transfers do not follow symbolic links or special files.

sftp-edit-remote-path = Edit remote path (Ctrl+L)
sftp-back = Back (Alt+←)
sftp-forward = Forward (Alt+→)

sftp-file-list-help = Double-click to download files or open folders · Type to find · Ctrl/Shift to select

sftp-conflict = Name conflict
sftp-review-conflict = Review conflict
sftp-keep-both = Keep both
sftp-merge = Merge
sftp-apply-batch = Apply to similar conflicts in this batch
sftp-conflict-upload = Already on server
sftp-conflict-download = Already on this device
sftp-conflict-incoming = Incoming
sftp-conflict-existing = Existing

sftp-failed-transfer-count = { $count } failed
sftp-transfer-failed = Failed
sftp-finishing = Finishing
sftp-remaining = { $percent } · { $size } left

sftp-failed-error = Failed: { $error }

sftp-file-manager-dialog = SFTP file manager…

sftp-finish-editing-before-changing-folders = Finish entering the name before changing folders.

sftp-modified = Modified

sftp-names-more-this-cannot-be-undone-only-files-and-empty =
    Remote directory: { $directory }
    { $names }{ $more }

    This cannot be undone. Only files and empty folders are deleted; nonempty folders are not deleted recursively.

sftp-only-regular-files-can-be-downloaded = Only regular files can be downloaded

sftp-overwrite = Overwrite

sftp-overwrite-existing-local-file = Replace the existing local file?

sftp-overwrite-cannot-replace-folders-symbolic-links-or-special-files = Only regular files can be replaced.

sftp-remote-files-session = Remote files · { $session }

sftp-restart-transfer = Restart transfer

sftp-resume-interrupted-transfer = Resume interrupted transfer

sftp-select-at-most-limit-files-at-a-time-download-larger = Select at most { $limit } files at a time; download larger sets in batches.

sftp-select-at-most-limit-files-at-a-time-upload-larger = Select at most { $limit } files at a time; upload larger sets in batches.

sftp-select-files-or-folders-to-upload = Select files or folders to upload

sftp-selected-item-count =
    { $count ->
        [one] { $count } item · { $selected } selected
       *[other] { $count } items · { $selected } selected
    }

sftp-session-transfer-count =
    { $count ->
        [one] { $session } · { $count } transfer
       *[other] { $session } · { $count } transfers
    }

sftp-skip = Skip

sftp-some-items-could-not-be-deleted-errors =
    Some items could not be deleted:
    { $errors }

sftp-the-directory-tree-exceeds-the-transfer-limit-10-000-entries = The directory tree exceeds the transfer limit (10,000 entries or 64 levels).

sftp-the-partial-file-is-longer-than-its-source-restart-the = The partial file is longer than its source. Restart the transfer.

sftp-the-partial-upload-changed-on-the-server-restart-the-transfer = The partial upload changed on the server. Restart the transfer.

sftp-the-remote-file-changed-while-downloading-restart-the-transfer = The remote file changed while downloading. Restart the transfer.

sftp-the-server-returned-an-invalid-rename-response = The server returned an invalid rename response.

sftp-the-source-changed-or-cannot-be-verified-restart-the-transfer = The source changed or cannot be verified. Restart the transfer.

sftp-the-source-changed-since-the-interrupted-transfer-restart-the-transfer = The source changed since the interrupted transfer. Restart the transfer.

sftp-the-source-changed-while-it-was-being-uploaded-restart-the = The source changed while it was being uploaded. Restart the transfer.

sftp-the-transfer-contains-too-many-long-filenames = The transfer contains too many long filenames.

sftp-this-server-does-not-support-atomic-overwrite-choose-rename-instead = This server does not support atomic overwrite. Choose Rename instead.

sftp-too-many-conflicting-filenames-choose-another-destination = Too many conflicting filenames. Choose another destination.

sftp-transfer-item-count =
    { $count ->
        [one] Transfers · { $count } item
       *[other] Transfers · { $count } items
    }

sftp-skipped = Skipped

sftp-transfer-counts = { $files } transferred · { $skipped } skipped

sftp-latest-batch = Latest batch · { $result }
sftp-waiting-for-directory = Stop following the terminal directory (waiting for the shell to report it)

sftp-local-name = Local name
sftp-local-name-required = Needs a local name
sftp-name-download = Rename for download
sftp-invalid-local-name = Enter a valid filename for this computer.
sftp-local-path = Local path
