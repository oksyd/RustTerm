# Ubuntu 26.04 remote desktop clipboard fix

GNOME Remote Desktop serves clipboard files through FreeRDP's WinPR library. The Ubuntu amd64 build of `libwinpr3-3` version `3.33.1+dfsg-0ubuntu0.26.04.1` fails to seek to byte 2147483648 in an outgoing file. The patch uses `SetFilePointerEx` with the full 64-bit offset.

## Install the local build

Extract the bundle on the **Ubuntu machine sharing its desktop**. From the extracted directory, preview the APT transaction and install it.

```sh
bash ./install-freerdp-clipboard-fix.sh --simulate
sudo bash ./install-freerdp-clipboard-fix.sh
```

The installer selects the FreeRDP packages already installed on that machine. Ubuntu's matching-version dependencies require upgrading them together. The local version suffix is `+rustterm1`. A newer Ubuntu version takes precedence during regular updates.

Restart GNOME Remote Desktop when an interruption is convenient. This disconnects the active RDP session. For **Desktop Sharing**, run the following as the desktop user from a local terminal or SSH session.

```sh
systemctl --user restart gnome-remote-desktop.service
```

For **Remote Login**, restart the system service with `sudo systemctl restart gnome-remote-desktop.service`. Reconnect, copy the file in Ubuntu, and paste into Windows Explorer. To check a transfer independently, compare `sha256sum` on Ubuntu with `Get-FileHash -Algorithm SHA256` in Windows PowerShell.

## Rebuild from the Ubuntu source package

Use an Ubuntu 26.04 build environment with source repositories enabled and `dpkg-dev`, `devscripts` and `build-essential` installed. Run these commands in a directory containing the patch.

```sh
version=3.33.1+dfsg-0ubuntu0.26.04.1
sudo apt-get build-dep "freerdp3=$version"
apt-get source "freerdp3=$version"
cd freerdp3-*/
cp ../freerdp-clipboard-large-files.patch debian/patches/
echo freerdp-clipboard-large-files.patch >> debian/patches/series
dpkg-source --before-build .
dch --newversion "${version}+rustterm1" --distribution resolute "Use 64-bit seeks for clipboard files."
dpkg-buildpackage -b -us -uc
```

The patch applies to the clipboard file range reader. The `packages/` directory in the bundle contains the resulting Ubuntu packages. [FreeRDP clipboard reader](https://github.com/FreeRDP/FreeRDP/blob/3.33.1/winpr/libwinpr/clipboard/synthetic_file.c#L1296-L1332)
