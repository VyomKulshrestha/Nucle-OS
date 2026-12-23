"""Calls Microsoft's Trellis BMA on one share of a pool's reads.

    <venv python> trellis_bma.py <TrellisBMA folder> <reads> <length> <share> <shares> <answers>

decoders.py runs this with the Python of a virtual environment that has what
the authors' modules import; nothing here is needed otherwise. It follows
the calls of their Experiment1.ipynb for real reads without a code: a rate-1
trellis, a drift of at most 15, look-ahead on, and the error rates that
notebook learned from strands 1 to 2,000 of the Clustered Nanopore Reads
set. A read whose length is off by more than the drift loses or gains bases
at random places, as in their one_iter.py. Every line of <answers> is one
strand of this share, empty where it has no reads.
"""

import sys
import types

P_DELETION, P_INSERTION, P_SUBSTITUTION = 0.01875390320814797, 0.01674582308540412, 0.02140018195696255
MAX_DRIFT = 15


def main():
    folder, reads, length, share, shares, answers = sys.argv[1], sys.argv[2], *map(int, sys.argv[3:6]), sys.argv[6]
    sys.path.insert(0, folder)
    # Their drawing code wants this package; nothing is drawn here.
    sys.modules["labellines"] = types.SimpleNamespace(labelLine=None, labelLines=None)
    import matplotlib

    matplotlib.use("Agg")
    import numpy as np
    from coded_ids_multiD import coded_ids_multiD
    from conv_code import conv_code
    from trellis_bma import trellis_bma

    code = conv_code()
    code.quar_cc(np.array([[1]]))
    code.make_trellis(length)
    code.make_encoder()
    trellis = coded_ids_multiD(4, 4, code.trellis_states, code.trellis_edges, code.time_type, 1, P_DELETION, P_SUBSTITUTION, P_INSERTION, MAX_DRIFT, input_prior=None)
    first, last = code.trellis_states[0][0], code.trellis_states[-1]
    random = np.random.default_rng(2021)

    def fitted(read):
        read = np.array(["ACGT".index(b) for b in read])
        if len(read) > length + MAX_DRIFT:
            return np.delete(read, random.choice(len(read), len(read) - length - MAX_DRIFT, replace=False))
        if len(read) < length - MAX_DRIFT:
            return np.insert(read, np.sort(random.choice(len(read) + 1, length - MAX_DRIFT - len(read))), 0)
        return read

    def decode(cluster):
        if not cluster:
            return ""
        best, _ = trellis_bma(trellis, [fitted(r) for r in cluster], first, last, lookahead=True)
        return "".join("ACGT"[int(b)] for b in best)

    with open(reads, encoding="ascii") as f, open(answers, "w", newline="\n") as out:
        blocks = f.read().split("=" * 20 + "\n")[1:]
        for block in blocks[share::shares]:
            out.write(decode(block.split()) + "\n")
            out.flush()


if __name__ == "__main__":
    main()
