# Recording the demo

[`demo.sh`](demo.sh) is a 20-second terminal demo of the queue: four agents' gates each ask for 60 %
of the machine's memory, so one runs and three wait in order, and `robosled status` shows the
running command and the queue at each step. It runs on a scratch state directory
(`ROBOSLED_STATE_DIR` in a fresh `/tmp/robosled-demo.*` directory), so it never touches the machine's real one. The
gates are `sleep`s: the demo shows the mechanics only.

With [asciinema](https://asciinema.org) and its GIF renderer
[agg](https://github.com/asciinema/agg):

```sh
asciinema rec --cols 132 --rows 30 -c docs/demo/demo.sh docs/demo/demo.cast
agg --font-size 16 docs/demo/demo.cast docs/demo/demo.gif
```

The README shows `demo.gif` under "What you see when commands do not fit". A `.cast` file can also be
uploaded to asciinema.org and linked instead of a GIF.
