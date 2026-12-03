TODO
____

## about desktop

* Top Panel
    - [x] notification tray
        - [x] notification stacking
    - [x] media player
    - [x] workspace button
    - [x] clipboard+
    - [x] battery
    - [x] power profile
    - [x] dark, light
    - [ ] night mode - meh! not science
    - [ ] vpn
    - [x] screenshot (region)
    - [x] bluetooth
    - [x] add a command to toggle panel?
    - [x] cpu ram applet
* Launcher
    - [x] text entry
    - [x] dock
        + [x] add a command to toggle dock
    - [x] pages
* [x] Command launcher
    - [x] command launcher history edition for V1 (text..)
* [ ] animations ? = UI feedback
    - [ ] hot corner
    - [x] dock
    - [x] launcher
    - ? gnome also animates workspace change but then it is a duplicate?


## about settings

`env XDG_CURRENT_DESKTOP=GNOME gnome-control-center` to run it and use it or compare.

| gnome-settings    | palobar                                      |
| ----------------- | -------------------------------------------- |
| wifi              | todo. but quicksettings already provide 99%. |
| network           | i would prefer some nm gui                   |
| bluetooth         | **todo**                                     |
| screens           | ☑ *Done* for v1.                             |
| sound             | ☑ *Done*.                                    |
| energy            | ☑ *Done*.                                    |
| multi task        | ☑ Done, in a sense...                        |
| appearance        | ☑ Done                                       |
| notification      | per app like gnome?                          |
| research          | tracker? app data ? |
| accounts          | todo, or not                                |
| share             | todo                                         |
| wellbeing         | todo                                         |
| mouse             | ☑ Done for v1.                               |
| keyb              | ☑ Done for v1.                               |
| colors            | todo ?                                       |
| printers          | ☑ *DONE*                                     |
| accessibilty      | todo                                         |
| private -lock     | todo                                         |
| private -gps      | todo                                         |
| private -history  | todo                                         |
| private -camera   | todo                                         |
| private -security | todo                                         |
| system-locale     | todo                                         |
| system-datetime   | todo                                         |
| system-users      | todo                                         |
| system-ssh        | todo                                         |
| system-about      | ☑ Done                                       |

More settings from "tweaks"

| gnome-adjustment | palobar                                      |
| ---------------- | -------------------------------------------- |
| font             | todo. but quicksettings already provide 99%. |
| rendering        | todo. but minor                              |
| cursor           | ☑ Done (in mouse)                            |
| icons            | to be done in appearance                     |
| startup apps     | *Parsing only?* *adding on top of?           |

## Meta

- [x] Change tech if too heavy or uneasy
  gjs/astal was fine for dev & usage (slighly high ram), but
  dependency is not suitable.
  rewrote to pure rust gtk.

- [ ] Be easy to install
  appimage proved feasible to solve the issue when ags/astal are not available.
  more testing need but "easy to install" may be solved

- [ ] Later - Plugins
  would be nice to be able to activate or not some applets
  drop some custom css


