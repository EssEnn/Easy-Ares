# Reading each test prompt once (standard-v2)

20 December 2026. Ares `b85c4346` (build `6e3b007d2a93`), RTX 4080 16 GB,
`--vram 14.8G`, Muse Glimmer 1.5 30B UD-IQ3_XXS, no drafter, `kv = q8`,
`parallel = 1`, the model's own sampling. A separate Easy-Ares from the
branch, two custom test runs one after the other:

- **A:** prompt sizes 4K to 256K, each read from nothing (`grow: false`),
  one reply each (context 291,840).
- **B:** the same sizes as one growing text (`grow: true`), the warm turn
  and three replies per size; recall at 16K and 128K, five depths in one
  prompt; the coding challenge with a 16,384-token room and a 4,096-token
  thinking budget (context 280,576).

## The whole read: grown against from nothing

B reads each size on top of the one before; the time to read it whole is
the earlier size's time for the part the cache gave, plus this step's.

| Size | A: read from nothing | B: step | B: whole read (sum) | Difference |
|---|---|---|---|---|
| 4K | 2.28 s | 2.40 s (from nothing) | 2.40 s | +5.3 % |
| 16K | 8.80 s | 6.88 s on top of 3,968 cached | 9.22 s | +4.8 % |
| 64K | 39.53 s | 30.82 s on top of 16,128 | 39.98 s | +1.1 % |
| 128K | 89.14 s | 50.14 s on top of 64,768 | 90.05 s | +1.0 % |
| 256K | 220.21 s | 130.50 s on top of 129,664 | 220.47 s | +0.1 % |

Ares reported no replayed tokens on these steps: each resumed at a cached
boundary just below the earlier prompt's end (3,968 of 4,068; 129,664 of
129,774). The small sizes differ most, as their reads are short and one
4K run is the whole of the 4K figure. Reading the sizes cost B 221 s
against A's 360 s, and against about 640 s for `standard-v1`, which read
each size up to 128K three times.

## Writing

The median of the cold and the two other replies, 256 tokens each, asked
for 1,000 words so none ended early (no `ignore_eos`):

| Size | A (one reply) | B (median of three, range) |
|---|---|---|
| 4K | 39.9 tok/s | 37.5 (36.2–37.6) |
| 16K | 39.6 | 37.6 (36.9–37.9) |
| 64K | 36.7 | 36.0 (36.0–36.4) |
| 128K | 34.2 | 34.1 (34.1–34.1) |
| 256K | 28.1 | 30.0 (30.0–30.1) |

The three replies of a size agree within 4 %. Between the runs the small
sizes differ by 5 %, about what two loads of the same model differ by.

The first other reply after the warm turn read again for a while (2.2 s at
4K, 6.6 s at 128K, 8.5 s at 256K) although Ares counted almost all of its
prompt as cached; the second took 0.15 to 0.4 s. That is the cost of
going back from the warm turn's conversation to the cold prompt, once per
size.

## Recall

All five facts of a size in one prompt, each in a vault of its own, asked
for one vault at a time, with a thinking budget of 1,536 tokens:

| Size | First question (reads the prompt) | The other four | Found |
|---|---|---|---|
| 16K | 9.0 s | 4.6 s, then 0.1 s each | 5 of 5 |
| 128K | 90.5 s | 5.9 s, then 0.2 s each | 5 of 5 |

`standard-v1` read the 128K prompt five times (about 450 s) for the same
answers. In the last standard run on this model (`standard-v1`, the Q2
drafter configuration) four of five recall replies came back empty, most
likely thinking that used up the 2,048-token reply; here every reply ended
on its own (`stop`), the longest after 1,552 tokens.

## Coding challenge

With a 4,096-token thinking budget in a 16,384-token room, Ares ended the
thinking at the budget and the model wrote its file: 15,593 tokens in
391 s, finish reason `stop`, a complete HTML file of 34,484 characters. In
the last standard run the same model thought for the whole 32,768-token
room (714 s) and wrote no file.
