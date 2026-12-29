function __palobar_at
    set -l words (commandline -opc)
    test (count $words) -eq (math (count $argv) + 1); or return 1
    test "$(string join ' ' -- $words[2..-1])" = "$(string join ' ' -- $argv)"
end

complete -c palobar -f
complete -c palobar -n '__palobar_at' -a start -d 'Start the panel and desktop services'
complete -c palobar -n '__palobar_at' -a quit -d 'Stop Palobar'
complete -c palobar -n '__palobar_at' -a version -d 'Print the Palobar version'
complete -c palobar -n '__palobar_at' -a help -d 'Show help'
complete -c palobar -n '__palobar_at' -s h -l help -d 'Show help'
complete -c palobar -n '__palobar_at' -a open -d 'Open a window'
complete -c palobar -n '__palobar_at' -a toggle -d 'Show or hide an interface element'
complete -c palobar -n '__palobar_at' -a close -d 'Close a popup or launcher'
complete -c palobar -n '__palobar_at' -a window -d 'Focus a window across workspaces'
complete -c palobar -n '__palobar_at' -a action -d 'Run a session action'
complete -c palobar -n '__palobar_at' -a search -d 'Query installed SearchProvider2 providers'
complete -c palobar -n '__palobar_at' -a screenshot -d 'Capture a screen region'
complete -c palobar -n '__palobar_at' -a get -d 'Print session information'
complete -c palobar -n '__palobar_at' -a service -d 'Start a Palobar service'

complete -c palobar -n '__palobar_at open' -a 'prefs command global-shortcuts workspaces launcher'
complete -c palobar -n '__palobar_at toggle' -a 'dock launcher quick-settings calendar clipboard'
complete -c palobar -n '__palobar_at close' -a 'popup launcher'
complete -c palobar -n '__palobar_at window' -a 'prev next'
complete -c palobar -n '__palobar_at action' -a 'lock logout power'
complete -c palobar -n '__palobar_at get' -a 'active-popup unread-count bar-state compositor'
complete -c palobar -n '__palobar_at service' -a global-shortcuts
complete -c palobar -n '__palobar_at action lock' -l no-wait -d 'Request locking and return immediately'
complete -c palobar -n '__palobar_at action power' -a 'on off'

complete -c palobar -n '__palobar_at search' -l list -d 'List search providers'
complete -c palobar -n '__palobar_at search' -l provider -d 'Query a single provider'
complete -c palobar -n '__palobar_at search' -l subsearch -d 'Test progressive search queries'
complete -c palobar -n '__palobar_at search' -l activate -d 'Activate a result'
