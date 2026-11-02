def main [...args: string] {
    let system_path = (^/usr/bin/getconf PATH | str trim)
    let home = ($env | get -o HOME | default "")
    let tmp = ($env | get -o TMPDIR)
    let env_args = if $tmp == null {
        [$"HOME=($home)", $"PATH=($system_path)"]
    } else {
        [$"HOME=($home)", $"TMPDIR=($tmp)", $"PATH=($system_path)"]
    }
    ^/usr/bin/env -i ...$env_args ...$args
}
