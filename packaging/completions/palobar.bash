_palobar_complete() {
    local candidates
    COMPREPLY=()

    case "$COMP_CWORD" in
        1) candidates='start quit version help open toggle close window action screenshot search get service --help -h' ;;
        2)
            case "${COMP_WORDS[1]}" in
                open) candidates='prefs command global-shortcuts workspaces launcher' ;;
                toggle) candidates='dock launcher quick-settings calendar clipboard' ;;
                close) candidates='popup launcher' ;;
                window) candidates='prev next' ;;
                action) candidates='lock logout power' ;;
                get) candidates='active-popup unread-count bar-state compositor' ;;
                service) candidates='global-shortcuts' ;;
                search) candidates='--list --provider --subsearch --activate --help' ;;
                *) return 0 ;;
            esac ;;
        3)
            case "${COMP_WORDS[1]} ${COMP_WORDS[2]}" in
                'action lock') candidates='--no-wait' ;;
                'action power') candidates='on off' ;;
                *) return 0 ;;
            esac ;;
        *) return 0 ;;
    esac

    mapfile -t COMPREPLY < <(compgen -W "$candidates" -- "${COMP_WORDS[COMP_CWORD]}")
}

complete -F _palobar_complete palobar
