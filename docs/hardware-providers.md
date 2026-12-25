# Hardware provider CLI

`nucle hardware export` can submit to `twist`, `idt`, `illumina`, and
`nanopore` without placing secrets on the command line or in a config file.
The config names environment variables that hold credentials; the generated
job file contains only provider job identifiers and request metadata.

Vendor submission is deliberately asynchronous:

```bash
nucle hardware export archive.nsl \
  --provider twist \
  --config twist.json \
  --job-file twist-job.jsonl \
  --confirm

nucle hardware status twist-job.jsonl --config twist.json
```

Inspect the provider boundary without credentials or network access:

```bash
nucle hardware capabilities
nucle hardware capabilities idt
nucle --json hardware capabilities
```

This reports the adapter's static request/profile contract, resumability, and
network requirement. It is not live instrument discovery and does not claim a
configured account or instrument is currently available.

The source program must still contain its language-level `confirm hardware`
or `confirm physical_key`, and the operator must still pass `--confirm` for
any cost-bearing or destructive batch. A configured `confirm-users` policy is
also checked before any provider request. Config loading does not bypass or
replace any of these gates.

## What a batch holds

A program that stores and deletes only in statements of its own is read as it
is written; its files need not be at hand. One that does so in a `let`, a
function, a closure or a loop, or by a name that a `let` gave, is run first,
against pools in memory, because only a run shows what it does there; its files
must then be readable, and an error in the run stops the export.

With `--pool-dir DIR` the program is one for the pool in that directory, as it is
for `nucle run`: a `for f in files of p` goes over the files that `p` has there, a
`delete` is of the file that a run would find, and one that is not there stops the
export. The pool is read, under the rules for its key that `run` has, and not
changed. Without `--pool-dir` nobody knows what is in it, and a note names each
such loop. `nucle hardware order` and `nucle plan` take `--pool-dir` in the same
way, and `NUCLEOS_POOL_DIR` does not count for any of them.

A name without its folder (`delete "report.txt"` for `2025/report.txt`) means the
one file it can be the end of, to a batch, an order and a plan as it does to a run.
If it can be more than one, the run stops, and so does the export.

A request names its file as `<pool>/<file>`, in `target` and in
`detail.file_name`. Done in order, the batch leaves a lab with the files the
program ends with, whatever the lab held before:

- A file the program leaves stored is synthesized once, where the program
  first stores it after its last delete of that name. So a copy is made before
  the delete that follows it, as in the program.
- A file the program deletes again is not synthesized. The last delete of a
  name is always asked for, since the lab may hold that file from before.

Each request for synthesis holds the strands to make, primers included, as
`nucle hardware order` writes them, and one more holds the archive header's.
The whole is one tube. Pools the program declares for Twist and for IDT are
two tubes, each with its own header, that share no primers. A pool declared
for a sequencer's profile is checked against no vendor's limits. `--flank`,
`--in-tube`, `--first-primer` and `--allow-difficult` mean what they mean for
[order sheets](#order-sheets). `let s = synthesise archive via Twist` asks for
what `archive` holds, which the requests for its files already do, so it is
left out. If the program does not run here, because a file is not at hand or
it deletes one it did not store, the batch names what to do and the command
says that the strands are missing; `twist` and `idt` are not sent such a
batch.

`nucle_lang/tests/export_model.rs` carries the batches of random programs out
on a model of a lab and compares. Stores that fail in the run are named, and
so is a `let` that sequences through a function: write `sequence ... confirm
hardware` at the top level to have it in the batch.

## Safety behavior

- Vendor configs are strict JSON: missing, unknown, or provider-mismatched
  fields are rejected.
- Secrets are loaded only from the named environment variables. Missing or
  empty variables stop the command before a job file or network request is
  created.
- Credential-bearing HTTP calls require HTTPS. Plain HTTP is accepted only
  for an explicit `localhost`, `127.0.0.1`, or `[::1]` test server.
- An order, or a launch at Illumina, is not sent to a host of Twist's, IDT's
  or Illumina's own unless the config says `"order_format_confirmed": true`,
  since its form is NucleOS's own: see [Twist](#twist), [IDT](#idt) and
  [Illumina](#illumina). The hosts go by name: `twistbioscience`,
  `twistbioscience-staging`, `twistdna`, `idtdna` and `illumina`, any
  subdomain of them, under any ending. Illumina's
  [list of endpoints](https://www.illumina.com/content/dam/illumina-support/documents/product-security/documentation-section/regional-instrument-endpoints/200070476_00_Regional_and_Instrument_Specific_Network_Endpoints_for_Illumina_Cloud_Services.pdf)
  (read on 24 December 2026) has `illumina.com` and, for China,
  `illumina.com.cn`; no other domain was found for the two vendors of DNA,
  whose regional sites are subdomains or paths. An address that leads to a
  vendor under another name is not recognised.
- A request goes to the address in the config and nowhere else. A redirect is
  not followed, for an order, a token or a status: it is an error that names
  where it points. The credentials would go along, and what another server
  answers says nothing about the order.
- An order counts as placed only on a 2xx answer that holds the order's id as
  text (`id`, or `Id` for BaseSpace), and a MinKNOW run as started only on an
  answer with the run's id. If the vendor may have taken the order all the same,
  as after a 2xx without an id, a redirect, a 5xx or a timeout, it is not known
  whether it was submitted: the message says to look for the order in the account
  there, or to ask, before sending it again, and `--json` has `"status": "Unknown"`.
  Anything else is a failure, and no order was placed.
- Vendor endpoint paths must remain on the configured host. Status templates
  contain exactly one `{id}` placeholder, and returned job IDs are validated
  and percent-encoded before use in a URL.
- Vendor source files are type- and profile-scoped: Twist accepts only `Twist`
  synthesis, IDT accepts only `IDT` synthesis, Illumina accepts only `Illumina`
  sequencing, and Nanopore accepts only `Nanopore` sequencing. Empty, mixed, destructive,
  QC, or recovery batches are rejected before job-file creation or network
  access instead of being silently coerced into a vendor payload.
- `--job-file` uses append-only JSON Lines and refuses to overwrite an existing
  file. Each accepted job token is flushed and synced before the next source is
  submitted, so an earlier accepted job remains resumable if a later source
  fails. If none was accepted, no job file is left. If the last record was cut short by a crash, `status` leaves it out
  with a warning and reads the others.
  A synthesis job's record also has the number of oligos ordered and
  the SHA-256 of their `name,sequence` lines, so it can be told later whether
  the program still gives what was ordered. Job files are in version 2 for
  this; version 1 is read as before, and earlier releases refuse version 2.
- A successful vendor export means `Submitted`, not `Complete`. Use
  `hardware status` until the provider reports a terminal state. A job is only
  Failed if the vendor says so. If the vendor cannot be asked, for want of a network
  or with a wrong password, or its answer is none, the state is not known: that is
  said with the reason, `--json` has `"status": "Unknown"`, and the command exits
  with 1. The job is what it was and the job file stays; asking again is safe, and
  ordering again is not.
- HTTP and MinKNOW connection/RPC calls have bounded five-second timeouts.
- Library callers can use `JobHandle::wait_timeout` or
  `Provider::execute_batch_timeout` to bound a complete job wait. A local
  timeout does not cancel the remote job; its resume token remains usable.

No live credentials are needed by the test suite. Twist, IDT, and Illumina CLI
tests use loopback HTTP stand-ins, and those that name a vendor's host send
what would leave to a proxy on loopback that passes nothing on. Nanopore uses
a generated test certificate and a loopback TLS gRPC MinKNOW stand-in to
exercise discovery, submission, resume, and status polling without an
instrument, from the adapter and from the CLI.

## Order sheets

The API adapters below need an account's private endpoints, and no
NucleScript program has yet been sent through one to a real synthesizer.
`nucle hardware order` produces what a person can submit through a
vendor's ordinary ordering page instead:

```bash
nucle hardware order archive.nsl --vendor twist --out order.fasta
nucle hardware order archive.nsl --vendor idt --out order.csv
```

A sheet that is there is replaced only with `--force`.

It runs the program as `nucle run` does, against pools in memory or on a copy
of the one that `--pool-dir` names, and orders the files that the program stored
and that are there when it ends: one stored by a statement, a `let`, a function, a
closure, a loop or a pipeline alike. What the pool had before has been made, and is
not ordered again. A
file the program deletes is not ordered, nor is one it only simulates
storing. Of a file stored more than once the last version is ordered, and
the command says so. A program that stops with an error writes no sheet; a
store that failed inside a `let` is named, since its file is not on the
sheet. So is a pool the program declares for the other vendor. `decode reads` is left out of the run: the reads come after the
order.

The sheet has one oligo per strand: the archive header's strands first
(`header_0`, ...), then each file's data and parity strands with their
primers (`archive_records.csv_d0`, `..._p0`). Because the header is
included, `nucle bootstrap inspect order.fasta` gives back the file table
from the sheet alone. One program and the same files always give the same
sheet.

The sheet is checked against the limits each vendor publishes, and none is
written if the vendor would refuse it:

| Vendor | File | Oligo length | Pool size |
|---|---|---|---|
| Twist | `.fasta` or `.csv` (`Name,Sequence`) | 20-350 nt | 2 oligos or more, no maximum [^twist-pool] |
| IDT oPools | `.csv` (`Name,Sequence`), pasted into the Excel template IDT's page provides | 40-350 nt | 2-384 oligos at 50 pmol, 10-2,000 at 10 pmol, 100-20,000 at 1 pmol |

[^twist-pool]: Twist's pages differ, all read on 24 December 2026. The
    [product sheet](https://www.twistbioscience.com/content/dam/twistbioscience/resources/2026-01/DOC-001054%20ProductSheet_Oligo%20Pools-REV12%20singles.pdf)
    (DOC-001054 REV 12, January 2026) says "Pool sizes have a minimum of 2
    sequences with no maximum", and the table on the
    [product page](https://www.twistbioscience.com/products/pooled-dna/oligo-pools)
    "No limits on pool size". Only the
    [amplification protocol](https://www.twistbioscience.com/content/dam/DOC_4060_Twist_Oligo_Pools_Amplification_Protocol_REV1_singles.pdf)
    (DOC-4060 REV 1.0) says pools start at 2,000. The code follows the
    product sheet: it is dated, and it is about ordering.

Each oligo is also checked as it will be made, primers and flanks included,
against the sequences the vendor says it has trouble with. Past one of
these limits an oligo comes back rare, wrong or not at all:

| Limit | Twist | IDT |
|---|---|---|
| GC content | 35-65% | 25-75% |
| A or T in a row | at most 13 | at most 9 |
| G or C in a row | at most 13 | at most 5 |

Neither vendor publishes a full set for oligo pools, so a number missing
there is the one it gives for its nearest product. Every figure on this
page, read on the vendor's own page on 24 December 2026:

| Figure | Page | Written for |
|---|---|---|
| Twist, 20-350 nt | [Oligo pool FAQ](https://www.twistbioscience.com/faq/oligo-pools) | pools |
| Twist, price tiers by length: 20-120, 121-150, 151-200, 201-250, 251-350 nt | Oligo pool FAQ | pools |
| Twist, pools of 2 sequences or more, no maximum | [Product sheet](https://www.twistbioscience.com/content/dam/twistbioscience/resources/2026-01/DOC-001054%20ProductSheet_Oligo%20Pools-REV12%20singles.pdf), DOC-001054 REV 12 [^twist-pool] | pools |
| Twist, 35-65% GC, "to avoid bad uniformity and high dropout" | [Oligo Pools Amplification Protocol](https://www.twistbioscience.com/content/dam/DOC_4060_Twist_Oligo_Pools_Amplification_Protocol_REV1_singles.pdf), DOC-4060 REV 1.0, last page | pools |
| Twist, no run of 14 or more | [Gene synthesis FAQ](https://www.twistbioscience.com/faq/gene-synthesis/are-there-any-sequence-limitationsdesign-guidelines-genes-which-i-should-follow) | genes |
| IDT, 40-350 nt and the three scales | [oPools page](https://www.idtdna.com/pages/products/custom-dna-rna/dna-oligos/custom-dna-oligos/opools-oligo-pools) | pools |
| IDT, 25-75% GC, no run of 10 or more A or T, or 6 or more G or C | [gBlocks FAQ](https://www.idtdna.com/pages/support/faqs/what-types-of-sequence-motifs-should-be-avoided-when-ordering-gblocks-gene-fragments-) | gene fragments |
| IDT, 6 or more G in a row are difficult to manufacture | [Article on G runs](https://www.idtdna.com/pages/education/decoded/article/modification-highlight-super-g-(8-aza-7-deazaguanosine)) | single oligos |

A sheet with an oligo past a limit is not written, and the command lists the
oligos and why. `--allow-difficult` writes it all the same, with
`_over-limits` at the end of each such oligo's name, so the sheet records
the choice.

Two more things are named without stopping the sheet. An oligo that holds a
stretch of 20 bases and its reverse complement folds back on itself. Both
vendors say hairpins and repeats can spoil an oligo and neither gives a
number, so the 20 is NucleOS's own figure. The command also counts the
oligos with 5 or more of one base in a row or a GC content outside 40-60%: the Yin-Yang codec's authors kept
their Twist pools within that ([Ping et al. 2022](https://doi.org/10.1038/s43588-022-00231-2)). No vendor refuses those.

### Strands a vendor can make

What the codecs write, over files of 20,000 bytes with 16 parity strands
per stripe, primers included (share of oligos past Twist's limits, past
IDT's, and outside the authors' practice above; random is five files, one
for Fountain):

| Codec | Strands | Random | English text | CSV | All zeros |
|---|---|---|---|---|---|
| ternary | data | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% |
| ternary | parity | 0, 6.9, 39% | 0, 6.3, 52% | 0, 3.1, 28% | 0, 1.6, 48% |
| yin-yang | data | 0, 5.3, 36% | 0.2, 0, 7% | 0, 0, 3% | 100, 100, 100% |
| yin-yang | parity | 0, 4.2, 37% | 0, 4.2, 33% | 0, 8.3, 42% | 88, 73, 90% |
| fountain | data | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% |
| fountain | parity | 0, 0.8, 27% | 0.8, 6.3, 27% | 0, 3.1, 29% | 0, 3.1, 26% |
| hedges | both | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% |
| yin-yang-screened | both | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% |
| ternary-screened | both | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% | 0, 0, 0% |

HEDGES numbers and encodes its parity strands like its data. Fountain, ternary
and Yin-Yang write parity bytes straight to bases, and Yin-Yang writes the
data's own patterns too. The last two codecs write each strand in the best of
[16 ways](architecture.md#screened-yin-yang-and-ternary).

An order writes the files of a pool that says `codec: YinYang` or `Ternary` in
the screened form of that codec, whose strands both vendors make well whatever
the file holds. The command names the codec of each file, and so does the
header on the sheet, by which `nucle restore` reads it. A Yin-Yang file too
large for the screened form (2,210,812 bytes at 2 parity strands per stripe,
where Yin-Yang takes 2,326,524) is ordered as it is, and the command says so.

`codec: Fountain` keeps its own droplets within the limits and not the parity
over them. Of 60,000 small files with 3 parity strands each, 7,033 of those
strands were past a limit of IDT's and 4 past one of Twist's. Such an order is
refused, and the command names the strands and what to change: `codec: YinYang`
for that pool, or for a file that is stored already the `migrate` command below.

That is for files a program stores. A file that is in a pool directory already
keeps its strands. To synthesize it, turn it into strands a vendor can make:

```bash
nucle migrate report.bin --codec yin-yang-screened
nucle bootstrap export strands.fasta
```

`bootstrap export` names every file with strands past a limit of either vendor,
with this command for it. A new file can be stored that way at once, with
`nucle store --codec yin-yang-screened` or `ternary-screened`. The header's
strands are HEDGES strands.

### Which codec to order in

Every strand of these three is within both vendors' limits, whatever the file
holds. In the stricter 40 to 60% GC and runs of 4, one ternary data strand in
25,000 is not, by a percent or two, nor is one `yin-yang-screened` strand in 10
million, which `nucle store` names. The codecs differ in how much DNA a file takes and in how many reads it needs.

| Codec | Bits per base, with primers and 16 parity strands to a full stripe | Bases to a strand, with primers |
|---|---:|---:|
| `yin-yang-screened` | 1.336 | 188 |
| `ternary-screened` | 0.914 | 202, parity 208 |
| `hedges` | 0.619 | 192 |

How many of 100 files of 1,000 random bytes come back from simulated nanopore reads
([channel.md](channel.md)): 10 per strand, drawn from 10 molecules of each strand,
in any order and both directions, with 95% intervals. The files are read as a pool
reads them, which sorts reads as `nucle restore` does. Plain Yin-Yang and ternary
are what a pool holds, and not what an order writes.

| Random files, parity strands per stripe | `yin-yang-screened` | `ternary-screened` | `hedges` | `yin-yang` | `ternary` |
|---|---:|---:|---:|---:|---:|
| random, 4 | 12 (7-20) | 18 (12-27) | 93 (86-97) | 7 (3-14) | 18 (12-27) |
| random, 8 | 62 (52-71) | 82 (73-88) | 100 (96-100) | 57 (47-66) | 76 (67-83) |
| random, 16 | 100 (96-100) | 100 (96-100) | 100 (96-100) | 100 (96-100) | 100 (96-100) |

From 10 Illumina reads per strand, 99 or 100 of 100 came back at 4 parity strands in
each of the five codecs, and all at 8 and 16.

Other files, given back by `nucle restore`, in percent of 200 files, or of 100 where
marked. They were read through a simulator of their own, before NucleOS had one that
draws reads from a number of molecules, and have not been taken again with it:

| File, parity strands per stripe | `yin-yang-screened` | `ternary-screened` | `yin-yang` | `ternary` |
|---|---:|---:|---:|---:|
| English text, 8 | 66 (59-72) | 77 (70-82) | 90 (85-93) | 82 (76-86) |
| CSV, 8 | 65 (58-71) | 73 (66-79) | 87 (82-91) | 78 (72-83) |
| zeros, 8 * | 80 (71-87) | | 32 (24-42) | |
| 0xFF, 8 * | 56 (46-65) | | 0 (0-4) | |
| zeros, 100 bytes, 8 * | 100 (96-100) | | 84 (76-90) | |
| English text, 16 * | 100 (96-100) | 100 (96-100) | | |

\* 100 files.

So `yin-yang-screened` with 16 parity strands is the one to begin with: it takes
the least DNA, and all 100 random files and all 100 of text came back. HEDGES is for
nanopore reads where there are few of them, few copies of the strands, or little
parity. It decodes each read on its own, insertions and deletions included, where
the others need a vote of several to come out right, and it takes twice the DNA.
`nucle parity FILE --codec CODEC --profile nanopore --coverage 10` says how many
parity strands a file needs in each codec, from its own strands through simulated
reads.

What the tables do not show:

- The simulation does not fail strands with much or little GC or with long runs
  more often, which vendors say happens. That is kind to plain Yin-Yang, whose
  strands of zeros and 0xFF are past both vendors' limits.
- Text and CSV do better in plain Yin-Yang at 8 parity strands, 90 and 87 against
  66 and 65. Its strands of text have fewer long runs than those of a random
  file, as the table of limits shows, and the screened ones hold a file as if it
  were random. More
  parity makes up for it.
- HEDGES was run on random files only.
- All files have 1,000 bytes. Zeros and 0xFF are one file each, read 100 times.

`--flank FORWARD,REVERSE` adds one primer pair to every oligo, header
strands included: the forward primer in front, the reverse primer's
reverse complement behind. The whole pool then amplifies, and takes
sequencing adapters, in one PCR, while each file's own primers stay inside
for picking one file out. The pair is refused, and no sheet written, if a
primer is outside 18-30 nt or 40-60% GC, has a run of four identical
bases, melts more than 5 °C from the other (64.9 + 41(GC - 16.4)/N), or
has its last 12 bases anywhere in the payload on either strand. These are
rules of thumb; the sequencing lab's own pair is the one to use. `nucle
bootstrap inspect order.fasta --flank FORWARD,REVERSE` keeps what lies
between the sites before reading the header, and `nucle restore reads.fastq
--flank FORWARD,REVERSE --out restored` rebuilds the files from the
sequencer's reads with no pool directory, whichever way the reads run and
with adapters on. It leaves files that are already in `restored` alone, names
them and exits with 1; `--force` replaces them.
[`scripts/pilot`](../scripts/pilot/README.md)
builds a whole pilot run on this: order sheets, a dry run on measured
channels, and the program that scores the sequencer's reads.

Each file on a sheet gets a primer pair of its own from a fixed library,
and the command prints which (`P0000: GGACAG... and CGCCGG...`; `--json`
lists them under `primers`). Every sheet starts with the library's first
pair, so two sheets that go into one tube must be told about each other:

```bash
nucle hardware order monday.nsl --vendor twist --out monday.fasta
nucle hardware order tuesday.nsl --vendor twist --in-tube monday.fasta --out tuesday.fasta
nucle hardware order friday.nsl --vendor twist --in-tube monday.fasta --in-tube tuesday.fasta --out friday.fasta
```

`--in-tube` takes an earlier sheet (FASTA or CSV, flanked or not) or a pool
directory (whose deleted files count too, since their strands may still be
in the tube). The new files get the pairs after the ones in use, and the
new archive header gets a number of strands no other header in the tube
has, which is how `nucle bootstrap inspect` and `nucle restore` tell the
headers of a mixture apart and list the files of all of them. A file name
the tube already holds is refused, and so is a sheet with too few of its
header strands to read it, since the new header could then be written like the one in the
tube and neither be read. `--first-primer NUMBER` picks the first
pair by hand, for a tube no sheet or directory describes; a pair that
`--in-tube` shows to be taken is an error. The command also names strands,
new or old, that hold the last 12 bases of a new file's primer outside its
own site, and files `nucle restore` could not rebuild from reads of the
mixture, which it tries before writing the sheet.

Every sequence must be plain A/C/G/T and every name unique. Names keep
letters, digits, `_`, `-` and `.`; file names that come out the same are
numbered, and none starts with a character a spreadsheet takes for a
formula. A sequence that is on the sheet twice is named: the parity strands of
a file that fits in one strand can be alike, except with HEDGES and Yin-Yang,
which number them, and a vendor may make them as one. For IDT the command lists the scales that take
a pool of that size, and for Twist the length tier its FAQ prices the pool
in (201-250 nt for the 202 and 208 nt strands of the ternary codec, 151-200 for
the 188 nt of Yin-Yang). IDT's oPools
entry page takes Excel files only (`.xlsx`, `.xls`) and, without an IDT
account, shows neither a template nor its column names, hence the CSV to
paste. That Twist takes a sequence file with one oligo per line is from
university core facilities' ordering instructions. Nothing is ordered;
check the sheet against the vendor's current page before uploading it.

## Twist

```json
{
  "provider": "twist",
  "base_url": "https://your-account-api.example",
  "order_path": "/orders",
  "status_path_template": "/orders/{id}",
  "email_env": "NUCLE_TWIST_EMAIL",
  "api_token_env": "NUCLE_TWIST_API_TOKEN",
  "auth_header_name": "Authorization",
  "email_header_name": "X-Twist-Email"
}
```

The order is one `POST` to `order_path`:

```json
{
  "name": "NucleOS oligo pool (23 oligos)",
  "product": "oligo pool",
  "constructs": [
    { "name": "pilot_pilot.txt_d0", "sequences": ["GGACAGGAGACG..."] }
  ]
}
```

It is sent only if every request in the batch has strands and Twist's limits
allow them. The answer must be a 2xx that holds the order's `id`.

**Twist's own API does not take this request, as far as is public**, so the
command refuses to send it to a [Twist host](#safety-behavior). TAPI's
reference needs an account. Its public clients
([DNA-scanner](https://github.com/Global-Biofoundries-Alliance/DNA-scanner/blob/master/Backend/Pinger/Twist.py),
[freegenes-python](https://github.com/vsoch/freegenes-python/blob/master/freegenes/main/twist.py),
read on 24 December 2026) place an order in four requests under
`/v1/users/<email>/`: constructs, their scores, a quote with a delivery
address, and the order with the quote's number and a payment method. They
send `Authorization: JWT <token>` and `X-End-User-Token`, and their
construct types are cloned genes and gene fragments, not oligos of a pool.
Use `nucle hardware order` and Twist's ordering page, or put a service of
your own at `base_url` that passes the order on. If your account's reference
shows that a Twist host takes the request as it is, set
`"order_format_confirmed": true`.

## IDT

```json
{
  "provider": "idt",
  "client_id_env": "NUCLE_IDT_CLIENT_ID",
  "client_secret_env": "NUCLE_IDT_CLIENT_SECRET",
  "username_env": "NUCLE_IDT_USERNAME",
  "password_env": "NUCLE_IDT_PASSWORD",
  "token_url": "https://www.idtdna.com/Identityserver/connect/token",
  "api_base_url": "https://your-account-api.example",
  "order_path": "/orders",
  "status_path_template": "/orders/{id}"
}
```

`token_url` defaults to the value shown, so the account's name and password go
to IDT for a token even if `api_base_url` is a service of your own; name that
service's address for tokens if it gives its own. The order is one `POST` to
`order_path`:

```json
{
  "name": "NucleOS oligo pool (23 oligos)",
  "product": "oligo pool",
  "items": [
    { "name": "pilot_pilot.txt_d0", "sequence": "GGACAGGAGACG..." }
  ]
}
```

**IDT's published API has no request that places an order.** Its
[Swagger](https://www.idtdna.com/restapi/swagger/ui/index) and Postman
descriptions, read on 24 December 2026, analyse oligos and read orders,
shipments and invoices; IDT's page on the API names cXML for placing them.
The command refuses to send the order to an IDT host unless the config says
`"order_format_confirmed": true`. Use `nucle hardware order` and the oPools
page, or a service of your own at `api_base_url`. The request does not hold
the scale: the sheet command lists the ones that take the pool.

## Illumina

```json
{
  "provider": "illumina",
  "base_url": "https://api.basespace.illumina.com/v2",
  "access_token_env": "NUCLE_ILLUMINA_ACCESS_TOKEN",
  "launch_path": "/applications/your-app-id/launch"
}
```

`base_url` defaults to the US BaseSpace v2 host shown. This adapter launches
and monitors a BaseSpace secondary-analysis `AppSession`; it does not
commission a physical sequencing run. The launch request is
`{ "inputs": [{ "name": "reads" }] }`, the names of the program's `sequence`
bindings: a program knows no BaseSpace data set. BaseSpace's published v2
[reference](https://developer.basespace.illumina.com/docs/content/documentation/rest-api/api-reference),
read on 24 December 2026, updates and stops analyses and has no request that
launches an application, so the command refuses to send this to an Illumina
host unless the config says `"order_format_confirmed": true`.

## Oxford Nanopore

Developer-token authentication:

```json
{
  "provider": "nanopore",
  "host": "127.0.0.1",
  "manager_port": 9502,
  "ca_certificate_path": "certs/minknow-ca.crt",
  "protocol_identifier": "sequencing/flow-cell-and-kit-specific-id",
  "auth": {
    "type": "developer-api-token",
    "token_env": "NUCLE_NANOPORE_TOKEN"
  }
}
```

Client-certificate authentication:

```json
{
  "provider": "nanopore",
  "host": "instrument-hostname",
  "manager_port": 9501,
  "ca_certificate_path": "certs/minknow-ca.crt",
  "protocol_identifier": "sequencing/flow-cell-and-kit-specific-id",
  "auth": {
    "type": "client-certificate",
    "cert_chain_path": "certs/client.crt",
    "private_key_path": "certs/client.key"
  }
}
```

One run is started per source. The names of the program's `sequence` bindings
become its `sample_id`, which MinKNOW files the output under.

Certificate paths are resolved relative to the config file. The protocol
identifier must come from the target MinKNOW installation for the loaded flow
cell and kit; there is no safe universal default.
