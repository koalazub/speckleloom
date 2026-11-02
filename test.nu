const justfile = (path self | path dirname | path join "justfile")
just --justfile $justfile test
exit $env.LAST_EXIT_CODE
