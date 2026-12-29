# How many players a server takes

Measured on 2026-12-29 with a program that plays an evening of ReRun: every player has an address, an account, a chat
connection and sockets of its own and does what the game does, with the real protocol. Of a hundred players 70 are in
matches (of 8 and 2) and 30 look for one: they get the list every 5 seconds, the friends page every 30, sit in parties.
A match lasts a minute; then everybody saves the profile and the achievements. 15 of a hundred guests cannot reach their
host and play over the relay, half of those with another edition of the game than the host, which takes three times the
line. Two of a hundred guests vanish in each match and come back.

The server had one or two cores of a Ryzen 7 7800X3D. **A core of a small rented server does perhaps half to a third of
that**: multiply the processor columns by two or three. Players and server were on one computer: no real line, no lost
packets of the internet, no wireless.

## An evening

One core, the defaults of 1.2.1.

| Players at once | Processor (busiest second) | Memory | Open files | Sign-in, middle / 99 % | List | Join | Relay, in and out | Out besides (lists, chat) |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 50 | 1 % (3) | 12 MB | 99 | 1 / 6 ms | 0.3 / 1.1 ms | 189 / 213 ms | 1 Mbit/s | 0.1 Mbit/s |
| 200 | 3 % (5) | 16 MB | 340 | 1 / 9 ms | 0.2 / 0.8 ms | 188 / 211 ms | 4 Mbit/s | 0.5 Mbit/s |
| 500 | 9 % (11) | 21 MB | 820 | 1 / 11 ms | 0.5 / 1.8 ms | 170 / 212 ms | 16 Mbit/s | 3 Mbit/s |
| 1000 | 13 % (15) | 31 MB | 1615 | 1 / 13 ms | 0.7 / 1.5 ms | 189 / 212 ms | 26 Mbit/s | 10 Mbit/s |
| 2000 | 32 % (35) | 50 MB | 3230 | 3 / 26 ms | 1.4 / 5.6 ms | 170 / 212 ms | 46 Mbit/s | 40 Mbit/s |

With two cores the numbers are the same: 34 % of one core for 2000 players. No relayed frame was lost in any of these
runs; the relay took less than 3 ms for 99 of 100. A second core helps with new players only (below).

A join is the time from choosing a room to the first relay answer. Most of it is the game's own steps, not the server.

**What gives way first**, in this order:

1. **New accounts.** A password is hashed for a sixth of a second of a core on purpose. One core here makes about 5.8
   accounts a second, a slow one two or three. The game waits 30 seconds for its answer. Players who have signed in
   before have a device key, which costs nothing.
2. **`relay_sessions`** (1024). Every guest takes one for as long as the match lasts, also those who reach their host
   directly, and keeps it a minute after leaving. With 2000 players 177 joins failed; with 4096, the default since
   1.2.1, none.
3. **`clients`** (4096 up to 1.2.0, then 6000). A player holds one or two connections: about 2500 players, then 3600.
4. **The line.** See below.
5. **The disk.** Every change is on the disk before it is confirmed: five syncs, one after the other on one thread. The
   runs above pretend that a sync takes 1 ms. With 4 ms a change takes 20, and 1000 players keep the thread busy without
   a pause when they arrive and when their matches end: a sign-in took up to 8 seconds, saving up to 10. Nothing was
   refused, and the relay, on a thread of its own, noticed nothing. Since 1.2.1 the journal file stays instead of being
   made and deleted for each change; on the disk of the test computer a change took 0.95 ms instead of 4.5. What a
   server's disk does (500 should take less than a second):

   ```sh
   sudo dd if=/dev/zero of=/var/lib/warriorspy/try bs=4k count=500 oflag=dsync; sudo rm /var/lib/warriorspy/try
   ```

## A rented machine

An estimate, not a measurement: a rented machine with six older cores, each a third as fast as the ones here. 2000
players at once take about one of the six. Four password checks at a time make about eight accounts a second, so 450 new
players in a minute come in without a queue; from about 700 in a minute the last ones wait longer than the 30 seconds of
the game. The relay has one thread: 400 guests at a time would fill its core there, and 200 leave it room. With 15 of a
hundred guests over the relay that is an evening of more than 2000 players. Then the line counts: 86 Mbit/s out for 2000
players, 36 for 1000.

## Many at the same time

| | One core | Two cores |
|---|---:|---:|
| 300 new players in one minute, all of coming, middle / 99 % / longest | 0.9 / 2.7 / 2.8 s | 0.2 / 0.3 / 0.4 s |
| the same with version 1.2.0 | 90 of the 300 needed 50 to 71 s, and 15 requests got no answer in time | 0.7 / 1.8 / 2.0 s |
| 1000 back after a restart, 99 % | 5.7 s | |
| 2000 back after a restart, 99 % | 6.6 s | 6.3 s |

Up to 1.2.0 a new player's password was hashed twice, and whoever gave up after 30 seconds could find the own name
taken. On a single core of half the speed 300 new players in a minute are still more than it can do, and the queue grows
by two players a second: **two cores for an evening to which hundreds of new players are invited**, or the invitation in
parts.

A match of 64 over the relay beside 295 new accounts in a minute on the one core: frames took 0.4 ms in the middle, 4 ms
for 99 %, 30 ms at most. 138 of about 1.1 million were lost, with the small socket buffers that Linux gives without the
`sysctl` below.

## The line

What the server receives and sends again for one match, everybody over the relay, with the packets' headers:

| Players | All the same edition | All guests with another edition than the host |
|---:|---:|---:|
| 2 | 0.25 Mbit/s | 0.5 Mbit/s |
| 8 | 1.6 Mbit/s | 3.6 Mbit/s |
| 64 | 19.6 Mbit/s | 37.5 Mbit/s |

That is 0.25 to 0.6 Mbit/s for each guest who needs the relay, and nothing for the others. The host of a relayed match
of 64 needs an upload of 12 to 30 Mbit/s: few homes have that.

1000 players at once, 700 of them in matches and all 600 guests over the relay: 176 Mbit/s and 140,000 packets a second
in and out, 54 % of the core. That is about where one core ends: 0.4 % of the frames were lost, all in one short pause,
and 3.4 % with the small socket buffers.

The list goes out whole each time, 140 bytes for each open game: 200 games are 30 KB, and 600 players who look every
five seconds 40 Mbit/s. With 1000 players it is 10.

`relay_total` (32 MiB a second) is 268 Mbit/s in and as much out.

## Several players behind one address

A family, a hall of residence, a mobile carrier. In the order in which a real evening gets there:

| Limit up to 1.2.0 | What happens | From |
|---|---|---|
| `accounts_per_hour` 10 | the 11th new player reads that there are too many | 11 new players in an hour, 31 in a day (`accounts_per_day`) |
| `handshakes_per_ip` 20 | requests are refused for some seconds; the games ask again | about 16 to 24 players, after a restart or when a match ends |
| `clients_per_ip` 64 | nobody else comes in, and the list stays empty for some of those who are | about 32 players; with 48 behind one address 41 came in |
| `relay_sessions_per_ip` 64 (ReRun) | the join fails | a host of 64 whose guests leave and come back within a minute |
| `udp_packets_per_ip` | up to 1.2.0 a host of more than 26 to 33 relayed guests lost frames: a quarter of all in a match of 64. Since then an address may send what its sessions may | |

With the defaults of 1.2.1 48 players behind one address came in, played over the relay and were all back 3 seconds
after a restart.

## Settings for a big evening

Since 1.2.1 the defaults are the ones that these numbers led to: `clients` 6000, `clients_per_ip` 160,
`accounts_per_hour` 30, `accounts_per_day` 60, `handshakes_per_ip` 60, `relay_sessions` 4096. So:

- Delete lines in `[limits]` that hold an older, smaller number.
- Give a title with matches of up to 64 `relay_sessions_per_ip=128` in its `[title:...]` section.
- `clients` stays below the `LimitNOFILE` (8192) of the service, with room for the website and the log.

They do not make guessing passwords easier: `login_failures` and `account_failures` stay.

`password_checks` stays 4, and never more than there are cores. With 700 new players in 15 seconds, on six cores of the
test computer: four checks made 23 accounts a second with 276 MB, six made 32 with 404 MB. Four are enough for 1400 new
players in a minute there, for about 450 on six older cores, and leave the other cores to everybody who plays already.

```sh
echo net.core.rmem_max=4194304 | sudo tee /etc/sysctl.d/60-warriorspy.conf && sudo sysctl --system
```

lets the UDP services have the buffers that they ask for, before the restart of the service.

To watch: `[metrics]`. `database_waited_microseconds` by `database_jobs` is what the disk makes everybody wait,
`relay_dropped` and `udp_refused` should stay near zero, `connections_refused` too.

## Not measured

- A rented server itself: its cores, its disk and its line, and what its provider does with tens of thousands of small
  packets a second.
- The released program: it is the same code with another C library (musl), whose memory handling is slower.
- Real players' lines, the other two games beside it, the website under load, cross-saves in the same minute.
- More than 2000 players, and longer than about four minutes at a time.
- How many players really need the relay. 15 of a hundred is a guess; with all of them see The line.
