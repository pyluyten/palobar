
Goal
____

- interface is 100% English.
- Code comments needs to be English too , it is not yet the case.
- every system call has to be async not to block gtk ui
- palobar allows user to pick & choose his techs
  However, palobar has to avoid hardcoded lists wherever possible
    + example 1, sway user might use sway config to set wallpaper / lockscreen while niri user might use palobar & yet another user prefers a 3rd party tool like hyprlock
    + example 2, some users run hypr polkit, some kde polkit, some palobar
- priority : using wayland protocols
  often it is necessary to fallback on compositor specific code
  this code should cleanly stay in compositors (not in bar.rs for example)


AGENTS
_____

also read AGENTS-local.md if this file exists.


