# Start order

A container start uses about 4 % of Bolt's functions. The linker would spread them over the whole program, and the kernel maps a program in blocks of 64 KB when they are first used. `start.ld` keeps these functions together, so that other features cost a start nothing.

`build.rs` passes the list to the linker for static release builds. It only changes where functions are, not what they do. A name that no longer exists has no effect, so the list can be out of date without harm.

Update the list when starts use new code, for example before a release:

```sh
bench/start-order/update.sh alpine:3.22 redis:7-alpine
```

Check the result with the page faults of a start. Fewer are better:

```sh
perf stat -r 100 -e page-faults bolt run --rm alpine:3.22 /bin/true
```
