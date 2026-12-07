palobar is a cheap clone of GNOME visual style for niri or sway, and a control-center. It *may* also be used for various services which may be disabled independantly : notification agent, polkit agent, wallpaper service, lockscreen, to easier having a desktop UX with a tiling wm. Rule: if any component is disabled, the widget is *destroyed*, so it does not consume any performance.

![bar](screenshot/top-bar.png)

# Why

GNOME UI is excellent. By far most usual complaint is lack of customization. Meantine I felt frustrated regarding wayland shells. So instead of reinventing the wheel palobar reproduces GNOME basic UI & allow to customize *some* stuff. (Note that some GNOME users already use tiling or scrolling principles, notably paperwm.)

Key  principles : inform and let the user choose

- no hard dep : runtime dep. Let the user pick these runtime deps or choose alternatives for clipboard, background, lockscreen...
- analyze running services, no install - for example show which portals are running
- parse compositor config, no change, *no overwriting*. The user is the one who owns his config.

Customization : you may enable disable the top bar or its individual applets, keep the dash or use dash to dock style, or always display dock. it is possible to write css, like the bar below (but ALL css is available, despite I shall rationalize those too many files).

![bar](screenshot/css.png)

# What

While in niri overview mode, it behaves like gnome.

![launcher](screenshot/overview.png)

It is also possible to trigger the launcher from a command, including inside sway (wm without overview).

![launcher](screenshot/launcher.png)

A run command bar allows to directly run programs, or run it inside your favourite term, and keep history for it. You may it its history.

![launcher](screenshot/run-command.png)

The control center allows to check various services like keyring or ibus/fcitx, and allow to edit non compositor items like Global Shortcuts.

<details>
<summary>Settings</summary>

+ a json will write what is only used by palobar, like 
  + wallpaper setup,
  + lockscreen setup,
  + favourite apps (pinned to dock)
+ gsettings write what is shared by gtk
  + color scheme
  + accent color
+ no amendment to niri config but live config + kdl may be shown
  + live config outputs
  + live config mouse theme
  + switch keyboard layout

![prefs output](screenshot/prefs-10output.png)

![prefs sound](screenshot/prefs-20sound.png)

![prefs power](screenshot/prefs-30power.png)

![prefs multitask](screenshot/prefs-40multitask.png)

![prefs multitask](screenshot/prefs-41multitask.png)

![prefs appearance](screenshot/prefs-50appearance.png)

![prefs fav apps](screenshot/prefs-51-applications.png)

![prefs portals](screenshot/prefs-52-applications.png)

![prefs notifications](screenshot/prefs-54-notifications.png)

![prefs keyboard](screenshot/prefs-60keyboard.png)

![prefs printers](screenshot/prefs-70printers.png)

![prefs security status](screenshot/prefs-80-security.png)

![prefs security lock](screenshot/prefs-82-security.png)

</details>

# Build & Usage

The code is now rust and mainly depends on gtk & gtk-layer-shell.

Principe : palobar should always display a message if some feature is unavaible because some component is missing.

- `niri`, `sway` are the only supported compositors atm.
- `swaybg` to set wallpaper
- `swayidle` and system PAM library is required for lock screen
- `wl-clipboard`, `cliphist`
- `NetworkManager` (`nmcli`)
- BlueZ (`bluetoothd`) for Bluetooth settings and device management
- `brightnessctl` for display brightness, when supported by the device
- PipeWire/WirePlumber (`wpctl`)
- `systemctl` for power actions
- CUPS (`lpstat`)

Add `grim`,`slurp` if you want to use palobar screenshot under sway (unlike niri, sway has no native screenshot).

## Niri Notes

If you click on the workspaces button in the top bar, niri might move the cursor. You may prevent this if you uncomment this in you `config.kdl`

```
// warp-mouse-to-focus
```

## using nix

under nixos (or just using nix), simply use `nix build`, `nix install` to make all components available.
then see "components"

## other

(PREFIX is optional)

```sh
make build
make install PREFIX="$HOME/.local"
```

and eventually install-pam

```sh
make install-pam
```

*Creates `/etc/pam.d/palobar` if it does not exist.*

then see "components"

dependencies for main distrib

| Distribution | Packages                                                                                                                |
| ------------ | ----------------------------------------------------------------------------------------------------------------------- |
| Arch Linux   | `base-devel rust pkgconf gtk4 gtk4-layer-shell gtksourceview5 libxkbcommon`                                             |
| Ubuntu       | `build-essential cargo rustc pkg-config libgtk-4-dev libgtk4-layer-shell-dev libgtksourceview-5-dev libxkbregistry-dev` |
| Fedora       | `gcc gcc-c++ make cargo pkgconf-pkg-config gtk4-devel gtk4-layer-shell-devel gtksourceview5-devel libxkbcommon-devel`   |

## components

The start point is to spawn `palobar run` and include it at wm startup. It will display the panel, and offer the various services provided these are enabled.

Almost everything may be run from the panel, however it is possible to directly invoke some component

* `palobar prefs` imitates gnome-control-center
* `palobar run-command` (alt+f2 type)
* `palobar toggle-launcher` is particularly helpful on sway because there is no overview.
* `palobar toggle-dock`

Run `palobar` without arg to view all options.

### Convenience appimage

<details>
<summary>FIXME, not active since rust port</summary>

an appimage is provided in git releases. Main point is you may use palobar without having to install astal which may be difficult to find.You may also build an appimage yourself reading instructions in packaging.

download the appimage and chmod +x then use appimage like this. Once tested, you may add shortcuts to niri config file.

`./<appimage>` to start the bar
`./<appimage>` ctl version to check the version or other ctl commands like listed in components
`./<appimage>` run-commands
`./<appimage>` prefs

</details>

# TODO

See [TODO](TODO.md).

### Experimental Global Shortcuts portal for Niri

This prototype asks for confirmation when an app registers shortcuts. Enter a GTK accelerator such as `<Super>a` next to the action you want and leave the other fields empty. Palobar saves choices per application and action and restores them when the application registers again. Open the Global Shortcuts window with `palobar global-shortcuts` or from Preferences → Keyboard → Shortcuts. Application requests use the same shortcut editor, focused on the requesting application. Saved Palobar edits apply when the application registers again.

The Nix package ships the backend descriptor. Under Niri, `palobar run` starts the separate `palobar global-shortcuts-service` process, which owns `io.Palobar.ShortcutPortal` on the session bus. Restarting the panel leaves the backend and its existing shortcuts running. When upgrading from the descriptor that used `io.Palobar.Panel`, rebuild the NixOS configuration and log out and back in so the portal reads the new descriptor. If you restart the backend itself, applications may need to register again.

For a flake-based NixOS configuration, import the module and enable Palobar:

```nix
imports = [ inputs.palobar.nixosModules.default ];
programs.palobar.enable = true;
```

This installs Palobar system-wide and enables its Global Shortcuts backend by default under Niri. For development, register the backend descriptor and use your local binary:

```nix
programs.palobar.enable = false;
programs.palobar.portal.enable = true;
```

In this mode, the module adds only the descriptor to the portal registry. Start `./target/debug/palobar run` from the checkout. Use `programs.palobar.portal.enable = false;` if you want the system package with the existing portal selection.

Apply the system configuration with `nixos-rebuild switch`. Keep your other portal preferences and backends. You can override the default backend selection in NixOS using `xdg.portal.config.niri."org.freedesktop.impl.portal.GlobalShortcuts"`.

You can also add this key under `[preferred]` in `~/.config/xdg-desktop-portal/niri-portals.conf` (under `$XDG_CONFIG_HOME` if set):

```ini
[preferred]
org.freedesktop.impl.portal.GlobalShortcuts=palobar
```

Keep the other entries in `[preferred]`. If creating the user file, start from the effective Niri portal preferences because only the first matching configuration file is read. A profile upgrade alone does not register the backend with the NixOS portal service.

Log out and back into Niri, start `palobar run`, then open Chrome and configure a global extension shortcut at `chrome://extensions/shortcuts`.
