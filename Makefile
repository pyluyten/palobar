CARGO ?= cargo
PREFIX ?= /usr/local
DESTDIR ?=
BINDIR ?= $(PREFIX)/bin
DATADIR ?= $(PREFIX)/share
APPLICATIONSDIR ?= $(DATADIR)/applications
DBUSSERVICESDIR ?= $(DATADIR)/dbus-1/services
PORTALSDIR ?= $(DATADIR)/xdg-desktop-portal/portals
ICONDIR ?= $(DATADIR)/icons/hicolor/128x128/apps
LANGUAGEDIR ?= $(DATADIR)/palobar/language-specs
BASHCOMPLETIONDIR ?= $(DATADIR)/bash-completion/completions
FISHCOMPLETIONDIR ?= $(DATADIR)/fish/vendor_completions.d
PAMDIR ?= /etc/pam.d
PAM_FLAVOR ?= auto
PALOBAR_BIN = target/release/palobar
PREFS_DESKTOP = io.Palobar.Preferences.desktop
SHORTCUT_PORTAL = io.Palobar.ShortcutPortal

.DEFAULT_GOAL := help

.PHONY: all help build install install-desktop install-portal install-completions install-pam uninstall-pam uninstall clean

all: build

help:
	@printf '%s\n' \
		'Palobar Make targets:' \
		'  make build       Build the release binary' \
		'  make install     Install Palobar files (run make build first)' \
		'  make uninstall   Remove files installed by make install' \
		'  make install-pam Install the optional PAM service' \
		'  make uninstall-pam Remove the unmodified Palobar PAM service' \
		'  make clean       Remove Cargo build artifacts' \
		'' \
		'Use PREFIX=... to change the install prefix (default: /usr/local).'

build:
	$(CARGO) build --release --locked

install:
	test -x "$(PALOBAR_BIN)" || { echo "Run 'make build' first." >&2; exit 1; }
	install -Dm755 "$(PALOBAR_BIN)" "$(DESTDIR)$(BINDIR)/palobar"
	install -Dm644 kdl.lang "$(DESTDIR)$(LANGUAGEDIR)/kdl.lang"
	install -Dm644 assets/palobar-prefs.png "$(DESTDIR)$(ICONDIR)/io.Palobar.Preferences.png"
	$(MAKE) install-desktop
	$(MAKE) install-portal
	$(MAKE) install-completions

install-desktop:
	install -d "$(DESTDIR)$(APPLICATIONSDIR)"
	printf '%s\n' '[Desktop Entry]' 'Type=Application' 'Name=Palobar Preferences' \
		'Exec="$(BINDIR)/palobar" open prefs' 'Icon=io.Palobar.Preferences' \
		'Categories=Settings;' > "$(DESTDIR)$(APPLICATIONSDIR)/$(PREFS_DESKTOP)"

install-portal:
	install -d "$(DESTDIR)$(DBUSSERVICESDIR)" "$(DESTDIR)$(PORTALSDIR)"
	printf '%s\n' '[D-BUS Service]' 'Name=$(SHORTCUT_PORTAL)' \
		'Exec="$(BINDIR)/palobar" service global-shortcuts' \
		> "$(DESTDIR)$(DBUSSERVICESDIR)/$(SHORTCUT_PORTAL).service"
	printf '%s\n' '[portal]' 'DBusName=$(SHORTCUT_PORTAL)' \
		'Interfaces=org.freedesktop.impl.portal.GlobalShortcuts;' \
		> "$(DESTDIR)$(PORTALSDIR)/palobar.portal"

install-completions:
	install -Dm644 packaging/completions/palobar.bash "$(DESTDIR)$(BASHCOMPLETIONDIR)/palobar"
	install -Dm644 packaging/completions/palobar.fish "$(DESTDIR)$(FISHCOMPLETIONDIR)/palobar.fish"

install-pam:
	@set -eu; \
	flavor="$(PAM_FLAVOR)"; \
	if [ "$$flavor" = auto ]; then \
		. /etc/os-release; \
		flavor="$${ID:-}"; \
	fi; \
	case "$$flavor" in \
		arch) template=packaging/pam/palobar.arch ;; \
		debian|ubuntu) template=packaging/pam/palobar.debian ;; \
		fedora) template=packaging/pam/palobar.fedora ;; \
		*) echo "Unsupported PAM profile '$$flavor'; set PAM_FLAVOR explicitly." >&2; exit 1 ;; \
	esac; \
	destination="$(DESTDIR)$(PAMDIR)/palobar"; \
	if [ -e "$$destination" ]; then \
		echo "Refusing to overwrite existing PAM service: $$destination" >&2; \
		exit 1; \
	fi; \
	install -Dm644 "$$template" "$$destination"

uninstall-pam:
	@set -eu; \
	destination="$(DESTDIR)$(PAMDIR)/palobar"; \
	if [ ! -e "$$destination" ]; then \
		echo "No Palobar PAM service found at $$destination."; \
		exit 0; \
	fi; \
	if cmp -s "$$destination" packaging/pam/palobar.arch || \
		cmp -s "$$destination" packaging/pam/palobar.debian || \
		cmp -s "$$destination" packaging/pam/palobar.fedora; then \
		rm -- "$$destination"; \
	else \
		echo "Refusing to remove modified PAM service: $$destination" >&2; \
		exit 1; \
	fi

uninstall:
	rm -f "$(DESTDIR)$(BINDIR)/palobar"
	rm -f "$(DESTDIR)$(LANGUAGEDIR)/kdl.lang"
	rm -f "$(DESTDIR)$(ICONDIR)/io.Palobar.Preferences.png"
	rm -f "$(DESTDIR)$(APPLICATIONSDIR)/$(PREFS_DESKTOP)"
	rm -f "$(DESTDIR)$(DBUSSERVICESDIR)/$(SHORTCUT_PORTAL).service"
	rm -f "$(DESTDIR)$(PORTALSDIR)/palobar.portal"
	rm -f "$(DESTDIR)$(BASHCOMPLETIONDIR)/palobar"
	rm -f "$(DESTDIR)$(FISHCOMPLETIONDIR)/palobar.fish"

clean:
	$(CARGO) clean
