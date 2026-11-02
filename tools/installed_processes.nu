export def installed-processes [commands: string] {
    $commands | lines | where {|command|
        $command =~ '/Applications/Prophesee Capture[.]app/Contents/(MacOS/|Resources/(capture_worker|record)[.]py( |$))'
    }
}
