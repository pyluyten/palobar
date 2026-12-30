**agnostic convenience shell**

palobar is a cheap clone of GNOME visual style for niri, sway or hyprland, and a control-center. It *may* also be used for various services which may be disabled independantly.

| feature            | comment                               |
| ------------------ | ------------------------------------- |
| notification agent | + notification panel like gnome       |
| wallpaper          | swaybg frontend                       |
| lockscreen         | native lock but uses swayidle         |
| clipboard history  |                                       |
| search providers   | gnome apps provide results to palobar |
| online calendar    | use secret ical                       |
| global shortcuts   | niri only                             |
| polkit agent       |                                       |

See Compositors support.

+ Rule: if any component is disabled, the widget/service is *destroyed*, so it does not consume any memory.
+ Other rule : palobar will not mess up your setup. It does not change compositor setup, does not change your systemd (process are directly spawned & stopped when palobar quit). More generally palobar tries to *provide information* so the user is able to configure (tell which notification agent is running, ...).

![bar](screenshot/top-bar.png)

# Why

GNOME UI is excellent. By far most usual complaint is lack of customization. Meantine I felt frustrated regarding wayland shells. So instead of reinventing the wheel palobar reproduces GNOME basic UI & allow to customize *some* stuff. (Note that some GNOME users already use tiling or scrolling principles, notably paperwm.)

Key  principles : inform and let the user choose

- no hard dep : runtime dep. Let the user pick & choose. palobar is NOT a DE and should behave fine no matter the setup.
- analyze running services, no install - for example show which portals are running
- parse compositor config, no change, *no overwriting*. The user is the one who owns his config.

Customization : you may enable disable the top bar or its individual applets, keep the dash or use dash to dock style, or always display dock. it is possible to write css, for example below I just changed bar opacity but all css is available.

![bar](screenshot/css.png)

# What

While in niri overview mode, it behaves like gnome. (It is also possible to disable workspace thumbnails or totally disable this overview feature.)

![launcher](screenshot/overview.png)

It is also possible to trigger the launcher from a command, including inside sway (wm without overview).

![launcher](screenshot/launcher.png)

A run command bar allows to directly run programs, or run it inside your favourite term, and keep history for it. You may edit its history.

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

Add `grim`,`slurp` if you want to use palobar screenshot under sway (unlike niri, sway has no native screenshot). `wl-screenrec` + `wlr-screencopy` if you want to use for screenrecord (any compositor).

## Niri Notes

If you click on the workspaces button in the top bar, niri might move the cursor. You may prevent this if you uncomment this in you `config.kdl`

```
// warp-mouse-to-focus
```

## using nix

under nixos (or just using nix), simply use `nix build`, `nix install` to make all components available.
then see "components"

it is also possible to install system wide

```nix
imports = [ inputs.palobar.nixosModules.default ];
programs.palobar.enable = true;
```
or alternatively only manage the global shortcuts system wide but it is probably only useful for me ! :) 


```nix
programs.palobar.enable = false;
programs.palobar.portal.enable = true;
```

You amy also enable palobar lock screen like this 
`programs.palobar.lock.enable = true;`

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

*Creates `/etc/pam.d/palobar` if it does not exist* to allow lock screen. Not needed if you prefer another lockscreen.

then see "components"

dependencies for main distrib

| Distribution | Packages                                                                                                                |
| ------------ | ----------------------------------------------------------------------------------------------------------------------- |
| Arch Linux   | `base-devel rust pkgconf gtk4 gtk4-layer-shell gtksourceview5 libxkbcommon`                                             |
| Ubuntu       | `build-essential cargo rustc pkg-config libgtk-4-dev libgtk4-layer-shell-dev libgtksourceview-5-dev libxkbregistry-dev` |
| Fedora       | `gcc gcc-c++ make cargo pkgconf-pkg-config gtk4-devel gtk4-layer-shell-devel gtksourceview5-devel libxkbcommon-devel`   |

## components

The start point is to spawn `palobar start` and include it at wm startup. It will display the panel if enabled, and offer the various services whenever activated.

Almost everything may be run from the panel, however it is possible to directly invoke some component

* `palobar open prefs` imitates gnome-control-center
* `palobar open command` (alt+f2 type)
* `palobar toggle launcher` is particularly helpful on sway because there is no overview.
* `palobar toggle dock`

Run `palobar help` to view all options.


### Global Shortcuts portal for Niri

If you enable it in the UI, it is no more needed to have gnome-control-center / gnome-settings-daemon to use global shortcuts under niri. Starting palobar will start the `palobar service global-shortcuts` process.

You need to precise in your niri-portals.conf to use it in `~/.config/xdg-desktop-portal/niri-portals.conf`

```ini
[preferred]
org.freedesktop.impl.portal.GlobalShortcuts=palobar
```

# Compositors support

palobar will not crash if you use a different compositor but some features will not be available.

When possible, palobar uses wl protocol. But even then, we have to know the compositor implements it.

And anyway, it is often required to directly call compositor : retrieving shortcuts, getting config, taking a screenshot, outputs, .. Sometimes the compositor does not have the feature & palobar should behave differently, for example allow hot corner management since sway has no overview, use external tool for screenshot since sway has no internal screenshot, ...

- OK  : niri, sway,
- WIP : hyprland


# Difference with GNOME

- Top panel
    + Left click workspace to go to a workspace (instead of : left click -> overview)
      and right click to view palobar specific workspace dialog
    + notification toast for calendar. I could add a setting though.
    + Calendar is *not* connect atm
    + Panel, on by default
        - Clipbard history
        - CPU/RAM is on by default
    + Quicksettings
        - Caffeine equivalent on by default
        - Screenshot calls compositor when possible
- Palobar has its own notification agent. Per app notif is not implemented.
- own global shortcut service,
- own lock screen
- Preferences
    + Many missing items , either in TODO or not
    + Multitaksk pref show compositor config + palobar config
    + Applications actually show prefered app / xdg portals or services
    + Some menus consider this is compositor responsibility :
        - mouse
        - keyboard

# TODO

See [TODO](TODO.md).


