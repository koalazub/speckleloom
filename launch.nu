const justfile = (path self | path dirname | path join "justfile")
just --justfile $justfile run
exit $env.LAST_EXIT_CODE
