"""Generate LaTeX tables and number macros for the paper from raw per-seed CSVs.

Usage: python -m sim.paper_tables --inp results --out ../paper

Every number is computed from the raw runs at full precision (mean and 95%
Student-t CI over seeds) and rounded once. A CI is printed whenever it is at
least 1% of the mean (or, for probabilities, at least 0.005 absolute).
"""

from __future__ import annotations

import argparse
import os

import numpy as np
import pandas as pd
from scipy import stats

W_SEED = 0.72


def mci(x):
    x = np.asarray(x, dtype=float)
    x = x[np.isfinite(x)]
    if x.size < 2:
        return float(x.mean()) if x.size else np.nan, 0.0
    return float(x.mean()), float(stats.t.ppf(0.975, x.size - 1) * x.std(ddof=1) / np.sqrt(x.size))


def fmt(m, h, d, prob=False, force=False, lead0=True, pct=False):
    """Format mean +- CI with d decimals; CI shown if relevant."""
    if pct:
        m, h = 100 * m, 100 * h
    s = f"{m:.{d}f}"
    show = force or (h >= 0.01 * abs(m) if not prob else h >= 0.005)
    if pct:
        show = force or h >= 0.01 * abs(m) or h >= 0.5
    if show:
        hs = f"{h:.{d}f}"
        if not lead0 and hs.startswith("0."):
            hs = hs[1:]
        if float(hs) == 0:
            return s + ("\\%" if pct else "")
        s += f"$\\pm${hs}"
    return s + ("\\%" if pct else "")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--inp", default="results")
    ap.add_argument("--out", default="../paper")
    a = ap.parse_args()
    I = lambda f: pd.read_csv(os.path.join(a.inp, f))
    os.makedirs(os.path.join(a.out, "tables"), exist_ok=True)
    T = lambda f: os.path.join(a.out, "tables", f)
    macros = {}

    def mac(name, val):
        macros[name] = val

    # ---------------- latency table
    lat = I("latency_runs.csv")
    names = [("FIFO", "FIFO"), ("Leader-BFT", "Leader-BFT"), ("DAG+BFT", "DAG+BFT"),
             ("ChronoSeq-fast", "\\cs{}-1"), ("ChronoSeq-safe", "\\cs{}-2")]
    rows = []
    for key, label in names:
        cells = [label]
        for n in (8, 16, 32, 64, 128):
            g = lat[(lat.system == key) & (lat.n == n)]
            for q in ("p50", "p99"):
                m, h = mci(g[q] * 1000)
                cells.append(f"{m:.0f}$\\pm${h:.0f}")
        rows.append(" & ".join(cells) + " \\\\")
    open(T("tab_lat.tex"), "w").write("\n".join(rows) + "\n")
    for key, tag in (("FIFO", "Fifo"), ("Leader-BFT", "Lead"), ("DAG+BFT", "Dag"), ("ChronoSeq-fast", "CsOne"), ("ChronoSeq-safe", "CsTwo")):
        for n, nt in ((8, "A"), (16, "B"), (32, "C"), (64, "D"), (128, "E")):
            g = lat[(lat.system == key) & (lat.n == n)]
            mac(f"lat{tag}{nt}", f"{mci(g.p50)[0]:.2f}")
            mac(f"lat{tag}{nt}ms", f"{mci(g.p50 * 1000)[0]:.0f}")
            mac(f"latp{tag}{nt}", f"{mci(g.p99)[0]:.2f}")

    for key, tag in (("FIFO", "Fifo"), ("Leader-BFT", "Lead"), ("DAG+BFT", "Dag"), ("ChronoSeq-fast", "CsOne"), ("ChronoSeq-safe", "CsTwo")):
        ms = [mci(lat[(lat.system == key) & (lat.n == n)].p50)[0] for n in (8, 16, 32, 64, 128)]
        mac(f"lat{tag}Lo", f"{min(ms):.2f}")
        mac(f"lat{tag}Hi", f"{max(ms):.2f}")

    br = I("latency_breakdown_runs.csv")
    for c in ("access", "fill", "certify", "await_cut", "agreement", "vdf_order", "cut_interval"):
        mac("brk" + c.replace("_", "").capitalize(), f"{mci(br[c] * 1000)[0]:.0f}")
    mac("wEmpMax", f"{br.w_emp_max.max() * 1000:.0f}")
    # mean phase times (s) for the pipeline figure, n = 32
    mac("pipeDelta", f"{mci(br.cut_interval)[0]:.3f}")
    mac("pipeRecv", f"{mci(br.phase_recv)[0]:.3f}")
    mac("pipePrep", f"{mci(br.phase_prepare)[0]:.3f}")
    mac("pipeCommit", f"{mci(br.phase_commit)[0]:.3f}")
    mac("pipeTpcMs", f"{mci(br.phase_commit - br.phase_recv)[0] * 1000:.0f}")
    # recommended protocol constants that the experiments do not exercise
    mac("kCarry", "32")
    mac("kCarrySec", f"{32 * mci(br.cut_interval)[0]:.1f}")
    mac("rhoRec", "1.02")
    mac("rhoMaxInfl", f"{100 * (1.02 ** 10 - 1):.0f}")
    mac("refSpreadMax", f"{br.ref_spread_max.max() * 1000:.0f}")
    lags, vcs = [lat.lagmax.max()], [lat.vc.sum()]
    for fname in ("microblock_runs.csv", "load_runs.csv", "jain_runs.csv"):
        d = I(fname)
        lags.append(d.lagmax.max()); vcs.append(d.vc.sum())
    frl = I("frontrun_runs.csv"); frl = frl[frl.system == "_lagmax"]
    lags.append(frl.success.max()); vcs.append(frl.success_honest_ingress.sum())
    mac("accLagMax", f"{max(lags) * 1000:.0f}")
    mac("accLagMaxS", f"{max(lags):.2f}")
    mac("benignVc", f"{int(sum(vcs))}")
    _sp = max(lat.spread.max(), I('microblock_runs.csv').spread.max(), I('load_runs.csv').spread.max())
    mac("wEmpMaxAll", f"{(_sp + 0.480 + 0.120) * 1000:.0f}")
    mac("wEmpMaxAllS", f"{np.ceil(1000 * (_sp + 0.480 + 0.120) - 1e-9) / 1000:.3f}")  # an upper bound: rounded up
    mac("spreadMaxAllS", f"{_sp:.3f}")
    mac("timerLateBenign", f"{int(lat.timer_late.sum())}")
    from sim.core import Config as _Cfg, ONE_WAY_S as _OW, sample_delay as _sd
    _c = _Cfg()
    _r = np.random.default_rng(12345)
    # messages on the inter-region link with the largest median one-way delay
    _i, _j = np.unravel_index(np.argmax(_OW), _OW.shape)
    _x = np.concatenate([_sd(_r, np.full(1_000_000, _OW[_i, _j]), _c) for _ in range(10)])
    mac("deltaExceed", f"{100 * (_x > _c.delta_bound).mean():.3f}\\%")
    mac("deltaMaxMs", f"{1000 * _x.max():.0f}")
    mac("spreadMaxAll", f"{max(lat.spread.max(), I('microblock_runs.csv').spread.max(), I('load_runs.csv').spread.max()) * 1000:.0f}")

    sw = I("vdf_sweep_runs.csv")
    base = mci(sw[sw.t_vdf == 0].p50)[0]
    # ChronoSeq without a VDF vs DAG+BFT (no ENDORSE round), n=32, same seeds
    dag32 = mci(lat[(lat.system == "DAG+BFT") & (lat.n == 32)].p50)[0]
    mac("costEndorse", f"{base - dag32:.2f}")
    mac("costEndorseMs", f"{(base - dag32) * 1000:.0f}")
    for key, tag in (("ChronoSeq-fast", "One"), ("ChronoSeq-safe", "Two")):
        mac(f"extraDag{tag}", f"{mci(lat[(lat.system == key) & (lat.n == 32)].p50)[0] - dag32:.2f}")
    for t, tag in ((0.75, "One"), (1.45, "Two"), (7.25, "Ten")):
        m = mci(sw[np.isclose(sw.t_vdf, t)].p50)[0]
        mac(f"vdfCost{tag}", f"{m - base:.2f}")
        mac(f"vdfLat{tag}", f"{m:.2f}")
    _one = mci(sw[np.isclose(sw.t_vdf, 0.75)].p50)[0]
    mac("vdfAddTwo", f"{mci(sw[np.isclose(sw.t_vdf, 1.45)].p50)[0] - _one:.2f}")
    mac("vdfAddTen", f"{mci(sw[np.isclose(sw.t_vdf, 7.25)].p50)[0] - _one:.1f}")
    hid = []
    for t in sorted(sw.t_vdf.unique()):
        if t > 0:
            m = mci(sw[np.isclose(sw.t_vdf, t)].p50)[0]
            hid.append(t - (m - base))
    mac("vdfHidden", f"{max(hid) * 1000:.0f}")

    # ---------------- consistency table
    co = I("consistency_runs.csv")
    co["vc"] = co.view_changes / co.epochs
    rows = []
    for (sig, sp, feq), lab in (((0.05, 0.0, 0), "0.05 / 0\\% & 0"), ((0.25, 0.01, 0), "0.25 / 1\\% & 0"),
                                ((0.5, 0.05, 0), "0.50 / 5\\% & 0"), ((0.05, 0.0, 3), "0.05 / 0\\% & 3 lanes"),
                                ((0.5, 0.05, 3), "0.50 / 5\\% & 3 lanes")):
        g = co[(np.isclose(co.sigma, sig)) & (np.isclose(co.spike, sp)) & (co.f_eq == feq)]
        c1 = fmt(*mci(g.local_div_epochs), 1, pct=True)
        c2 = fmt(*mci(g.local_incons_vertices), 1, pct=True)
        c3 = fmt(*mci(g.vc), 1, pct=True)
        p50 = fmt(*mci(g.p50), 2, lead0=False)
        p99 = fmt(*mci(g.p99), 2, lead0=False)
        if feq:
            rows.append(f"{lab} & {c1} & {c2} & \\multicolumn{{2}}{{c}}{{as without equiv.}} \\\\")
        else:
            rows.append(f"{lab} & {c1} & {c2} & {c3} & {p50} / {p99} \\\\")
    open(T("tab_cons.tex"), "w").write("\n".join(rows) + "\n")
    g0 = co[(np.isclose(co.sigma, 0.05)) & (co.f_eq == 0)]
    mac("consIncons", f"{100 * mci(g0.local_incons_vertices)[0]:.0f}")
    mac("consVcMax", f"{100 * co.groupby(['sigma', 'spike', 'f_eq']).vc.mean().max():.1f}")

    # ---------------- race table
    rc = I("race_runs.csv")
    sysl = [("FIFO", "FIFO"), ("Leader-BFT", "Leader-BFT"), ("Median-TS", "Median-TS"), ("DAG+BFT", "DAG+BFT"),
            ("ChronoSeq-vertex", "per-vertex tickets"), ("ChronoSeq", "\\cs{}")]
    rows = []
    for key, lab in sysl:
        cells = [lab]
        for s in ("SYD", "SIN", "PDX", "MULTI"):
            g = rc[(rc["mode"] == "copies") & (rc.system == key) & (rc.searcher == s)]
            cells.append(fmt(*mci(g.win), 2, prob=True, lead0=False))
        g = rc[(rc["mode"] == "sybil") & (rc.system == key) & (rc.searcher == "MULTI")]
        cells.append(fmt(*mci(g.win), 2, prob=True, lead0=False))
        rows.append(" & ".join(cells) + " \\\\")
    open(T("tab_race.tex"), "w").write("\n".join(rows) + "\n")
    for key, tag in (("ChronoSeq", "Cs"), ("DAG+BFT", "Dag"), ("Leader-BFT", "Lead"), ("Median-TS", "Med"), ("ChronoSeq-vertex", "Vert"), ("FIFO", "Fifo")):
        for mode, mt in (("copies", "C"), ("sybil", "S")):
            g = rc[(rc["mode"] == mode) & (rc.system == key) & (rc.searcher == "MULTI")]
            mac(f"race{tag}{mt}", f"{mci(g.win)[0]:.2f}")
    _oth = rc[(rc["mode"] == "copies") & (rc.system != "ChronoSeq") & (rc.searcher == "MULTI")].groupby("system").win.mean()
    mac("raceOthMin", f"{np.floor(_oth.min() * 100) / 100:.2f}")
    others = rc[(rc["mode"] == "copies") & (rc.system == "ChronoSeq") & (rc.searcher != "MULTI")].groupby("searcher").win.mean()
    mac("raceCsOthLo", f"{others.min():.2f}")
    mac("raceCsOthHi", f"{others.max():.2f}")

    # ---------------- jain
    j = I("jain_runs.csv")
    mac("jainFifoLo", f"{j.groupby('workload').jain_FIFO.mean().min():.3f}")
    mac("jainFifoHi", f"{j.groupby('workload').jain_FIFO.mean().max():.3f}")
    others = pd.concat([j.groupby('workload')[c].mean() for c in ("jain_LeaderBFT", "jain_DAGBFT", "jain_ChronoSeq")])
    mac("jainOthLo", f"{np.floor(others.min() * 1000) / 1000:.3f}")

    # ---------------- inversions
    inv = I("inversion_runs.csv")
    u = inv[inv.workload == "uniform"]
    for sysn, tag in (("ChronoSeq", "Cs"), ("DAG+BFT", "Dag"), ("Median-TS", "Med"), ("FIFO", "Fifo"), ("Leader-BFT", "Lead")):
        for lo, lt in ((50, "A"), (100, "B"), (200, "C"), (400, "D")):
            g = u[(u.system == sysn) & (u.gap_lo == lo)]
            mac(f"inv{tag}{lt}", f"{100 * mci(g.inversion)[0]:.{3 if lo == 400 else 1}f}")
            mac(f"inv{tag}{lt}ci", fmt(*mci(g.inversion), 1 if lo != 400 else 3, pct=True))

    # ---------------- frontrun
    fr = I("frontrun_runs.csv")
    for sysn, tag in (("DAG+BFT", "Dag"), ("Median-TS", "Med"), ("ChronoSeq-vertex", "Vert"), ("ChronoSeq", "Cs"),
                      ("ChronoSeq-k4", "CsFour"), ("ChronoSeq-k16", "CsSixteen"), ("Seed-before-cut", "Seed"), ("Leader-BFT", "Lead"),
                      ("ChronoSeq-k2", "CsTwoS"), ("ChronoSeq-k8", "CsEight"), ("ChronoSeq-k32", "CsThirtyTwo"),
                      ("ChronoSeq-k64", "CsSixtyFour"), ("ChronoSeq-hash", "CsHash")):
        for f, ft in ((1, "A"), (4, "B"), (7, "C"), (10, "D")):
            g = fr[(fr.system == sysn) & (fr.f == f)]
            mac(f"fr{tag}{ft}", f"{mci(g.success)[0]:.2f}")
            mac(f"frh{tag}{ft}", f"{mci(g.success_honest_ingress)[0]:.2f}")
    for sysn, tag in (("_exclusion", "Excl"), ("_veto", "Veto"), ("_reach", "Reach")):
        for f, ft in ((1, "A"), (4, "B"), (7, "C"), (10, "D")):
            g = fr[(fr.system == sysn) & (fr.f == f)]
            mac(f"fr{tag}{ft}", f"{100 * mci(g.success_honest_ingress)[0]:.1f}")
    for f, ft in ((1, "A"), (4, "B"), (7, "C"), (10, "D")):
        g = fr[(fr.system == "_byz_ingress") & (fr.f == f)]
        mac(f"frByzIn{ft}", f"{100 * mci(g.success)[0]:.1f}")
        mac(f"frByzIn{ft}ci", fmt(*mci(g.success), 1, pct=True))
        for sysn, tag in (("_exclusion", "Excl"), ("_veto", "Veto")):
            g = fr[(fr.system == sysn) & (fr.f == f)]
            mac(f"fr{tag}{ft}ci", fmt(*mci(g.success_honest_ingress), 1, pct=True))
        for sysn, tag in (("ChronoSeq", "Cs"), ("Leader-BFT", "Lead"), ("Median-TS", "Med"), ("ChronoSeq-k4", "CsFour"), ("DAG+BFT", "Dag")):
            g = fr[(fr.system == sysn) & (fr.f == f)]
            mac(f"fr{tag}{ft}ci", fmt(*mci(g.success), 2, prob=True, lead0=False))
            mac(f"frh{tag}{ft}ci", fmt(*mci(g.success_honest_ingress), 2, prob=True, lead0=False))
        # paired difference Leader-BFT - ChronoSeq (same seeds)
        a_ = fr[(fr.system == "Leader-BFT") & (fr.f == f)].set_index("seed").success
        b_ = fr[(fr.system == "ChronoSeq") & (fr.f == f)].set_index("seed").success
        mac(f"frDiffLead{ft}", fmt(*mci((a_ - b_).values), 2, prob=True, lead0=False, force=True))
    ci_max = fr[~fr.system.str.startswith("_")].groupby(["system", "f"]).success.apply(lambda s: mci(s)[1]).max()
    mac("frCiMax", f"{np.ceil(ci_max * 100) / 100:.2f}")   # rounded up: "all CIs <= x"

    # ---------------- attack table
    ce = I("censor_runs.csv")
    wh = I("withhold_runs.csv")
    wh["vc"] = wh.vc_frac
    rows = []
    for f in (0, 1, 4, 7, 10):
        c = ce[ce.f == f]
        w = wh[wh.f == f]
        cells = [str(f), fmt(*mci(c.tgt_p50), 2, lead0=False), fmt(*mci(c.tgt_p99), 2, lead0=False),
                 fmt(*mci(c.tgt_max), 2, lead0=False), fmt(*mci(w.p50), 2, lead0=False),
                 fmt(*mci(w.p99), 2, lead0=False), fmt(*mci(w.vc), 1, pct=True)]
        rows.append(" & ".join(cells) + " \\\\")
    open(T("tab_attack.tex"), "w").write("\n".join(rows) + "\n")
    for f, ft in ((1, "A"), (4, "B"), (7, "C"), (10, "D")):
        c = ce[ce.f == f]
        mac(f"censVc{ft}", f"{100 * c.vc.sum() / c.epochs.sum():.1f}")
    c0, c10 = ce[ce.f == 0], ce[ce.f == 10]
    mac("censDelta", f"{mci(c10.tgt_p50)[0] - mci(c0.tgt_p50)[0]:.2f}")
    mac("censMax", f"{mci(c10.tgt_max)[0]:.2f}")
    mac("censMaxAll", f"{ce.tgt_max.max():.2f}")   # largest delay in any run
    mac("whPnineA", f"{mci(wh[wh.f == 0].p99)[0]:.2f}")
    mac("whPnineD", f"{mci(wh[wh.f == 10].p99)[0]:.2f}")
    mac("whVcD", f"{100 * mci(wh[wh.f == 10].vc)[0]:.0f}")

    # ---------------- ablation table (race = copies mode MULTI; frontrun f=1/f=10)
    def race(sysn):
        g = rc[(rc["mode"] == "copies") & (rc.system == sysn) & (rc.searcher == "MULTI")]
        return fmt(*mci(g.win), 2, prob=True, lead0=False)

    def fr2(sysn):
        out = []
        for f in (1, 10):
            g = fr[(fr.system == sysn) & (fr.f == f)]
            out.append(fmt(*mci(g.success), 2, prob=True, lead0=False))
        return "/".join(out)

    def p50(sysn, n=32):
        g = lat[(lat.system == sysn) & (lat.n == n)]
        return f"{mci(g.p50)[0]:.2f}"
    ld = I("load_runs.csv")
    sl = ld[(ld.system == "ChronoSeq (single lane)") & (ld.load == 5000)]
    rows = [
        f"FIFO & yes & 7.9/81 & {p50('FIFO')} & {race('FIFO')} & 1.00/1.00 \\\\",
        f"Leader-BFT & yes & 250$^{{\\dagger}}$ & {p50('Leader-BFT')} & {race('Leader-BFT')} & {fr2('Leader-BFT')} \\\\",
        "Lanes, local ready sets & \\textbf{no} & -- & -- & -- & -- \\\\",
        f"Lanes+cut, determ. & yes & 250 & {p50('DAG+BFT')} & {race('DAG+BFT')} & {fr2('DAG+BFT')} \\\\",
        f"Lanes+cut, Median-TS & yes & 250 & {p50('DAG+BFT')} & {race('Median-TS')} & {fr2('Median-TS')} \\\\",
        f"\\ +VDF, seed before cut & yes & 250 & {p50('DAG+BFT')} & -- & {fr2('Seed-before-cut')} \\\\",
        f"\\ +VDF, per-vertex & yes & 250 & {p50('ChronoSeq-fast')} & {race('ChronoSeq-vertex')} & {fr2('ChronoSeq-vertex')} \\\\",
        f"\\ +VDF, per-sender (\\cs{{}}) & yes & 250 & {p50('ChronoSeq-fast')} & {race('ChronoSeq')} & {fr2('ChronoSeq')} \\\\",
        f"\\cs{{}}, single lane & yes & 7.8 & {mci(sl.p50)[0]:.2f}$^{{\\ast}}$ & -- & -- \\\\",
    ]
    open(T("tab_abl.tex"), "w").write("\n".join(rows) + "\n")

    # ---------------- load / micro-block
    for sysn, tag in (("ChronoSeq", "Cs"), ("DAG+BFT", "Dag")):
        for load, lt in ((200000, "A"), (225000, "B")):
            g = ld[(ld.system == sysn) & (ld.load == load)]
            mac(f"load{tag}{lt}", f"{mci(g.p50)[0]:.2f}")
            mac(f"loadp{tag}{lt}", f"{mci(g.p99)[0]:.2f}")
    mb = I("microblock_runs.csv")
    for load, lt in ((50000, "A"), (150000, "B")):
        g = mb[mb.load == load].groupby("mb_kib").p50.mean() * 1000
        mac(f"mbLo{lt}", f"{g.min():.0f}")
        mac(f"mbHi{lt}", f"{g.max():.0f}")
        mac(f"mbRange{lt}", f"{g.max() - g.min():.0f}")

    # ---------------- measured CPU costs (bench/) and per-node core budget
    if os.path.exists(os.path.join(a.inp, "bench_vdf.csv")):
        vd = I("bench_vdf.csv")
        cal = vd[vd.kind == "calib"]
        rates = cal.iters / cal.prove_s
        mac("vdfIps", f"{rates.median() / 1000:.0f}k")
        mac("vdfIpsMin", f"{rates.min() / 1000:.0f}k")
        mac("vdfIpsMax", f"{rates.max() / 1000:.0f}k")
        for tgt, tag, sim_t in ((0.72, "One", 0.75), (1.44, "Two", 1.45)):
            g = vd[(vd.kind == "target") & np.isclose(vd.target_s, tgt)]
            if len(g) == 0:
                continue
            mac(f"vdfIters{tag}", f"{g.iters.iloc[0] / 1000:.0f}k")
            mac(f"vdfProve{tag}", f"{g.prove_s.mean():.2f}")
            mac(f"vdfProveMin{tag}", f"{g.prove_s.min():.2f}")
            mac(f"vdfProveMax{tag}", f"{g.prove_s.max():.2f}")
            mac(f"vdfExtra{tag}", f"{g.prove_s.mean() - sim_t:.2f}")
        mac("vdfVerifyMs", f"{vd.verify_ms.median():.1f}")
        mac("vdfVerifyMaxMs", f"{vd.verify_ms.max():.1f}")
        for c in (1, 2):
            g = vd[(vd.kind == "conc") & (vd.conc == c)]
            mac(f"vdfConc{'One' if c == 1 else 'Two'}", f"{g.prove_s.mean():.2f}")
        # near-capacity latency by committee size and the vertex rate (bench/sim_rates.py)
        rt = I("bench_rates.csv").groupby(["n", "load"]).mean(numeric_only=True).reset_index()
        mac("scaleHiSmall", f"{rt[(rt.n == 32) & (rt.load == 225000)].p50_fast.iloc[0]:.2f}")
        mac("scaleHiLarge", f"{rt[(rt.n == 128) & (rt.load == 225000)].p50_fast.iloc[0]:.2f}")
        _vr = rt[rt.load == 20000].groupby("n").vertex_rate_per_lane.mean()
        mac("cpuVertexRateLo", f"{_vr.min():.0f}")
        mac("cpuVertexRateHi", f"{_vr.max():.0f}")
        # what forwarding every availability certificate once would cost a node at n = 128 and
        # 20k tx/s: n*v certificates per second, each sent to n-1 peers (CertMsg: 7 + 2 + 4 + 32 + n/8 + 96 bytes)
        _v = float(rt[(rt.n == 128) & (rt.load == 20000)].vertex_rate_per_lane.iloc[0])
        mac("fwdShareE", f"{100 * 128 * _v * 127 * (7 + 2 + 4 + 32 + 16 + 96) / 125e6:.0f}")
    # size of the implementation (Rust sources of node/crates, without the tests, the generated
    # tables, the vendored libsecp256k1 and the crate gorand, which reproduces routines of Go's
    # standard library and is no part of the protocol or its drivers)
    _nd = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "node", "crates")
    if os.path.isdir(_nd):
        _loc = 0
        for root, _, files in os.walk(_nd):
            if os.sep + "src" not in root or "libsecp256k1" in root or os.sep + "gorand" + os.sep in root + os.sep:
                continue
            for fn in files:
                if fn.endswith(".rs") and fn not in ("tables.rs", "costs_bench.rs"):
                    _loc += sum(1 for _ in open(os.path.join(root, fn), errors="replace"))
        mac("implLoc", f"{round(_loc, -2):,}".replace(",", "{,}"))
    # concurrent VDF evaluations: ceil(T_VDF / cut interval)
    _ci = mci(br.cut_interval)[0]
    mac("vdfCoresOne", f"{int(np.ceil(0.75 / _ci))}")
    mac("vdfCoresTwo", f"{int(np.ceil(1.45 / _ci))}")
    # ---------------- carry-over expiry K under scaled network delays
    if os.path.exists(os.path.join(a.inp, "kscale_runs.csv")):
        ks = I("kscale_runs.csv")
        rows = []
        for sc, st in ((0.25, "A"), (0.5, "B"), (1.0, "C"), (2.0, "D"), (4.0, "E")):
            cells = [f"{sc:g}", f"{0.12 * sc:.2f}"]
            g0 = ks[np.isclose(ks.scale, sc)]
            cells.append(f"{mci(g0.cut_interval)[0]:.2f}")
            mac(f"ksCi{st}", f"{mci(g0.cut_interval)[0]:.2f}")
            for mode, mt in (("fixed", "F"), ("scaled", "S")):
                g = g0[g0["mode"] == mode]
                cells.append(f"{mci(g.tgt_max)[0]:.1f}")
                cells.append(f"{int(g.span_tgt_max.max())}")
                mac(f"ksSpan{mt}{st}", f"{int(g.span_tgt_max.max())}")
                mac(f"ksMax{mt}{st}", f"{mci(g.tgt_max)[0]:.1f}")
            rows.append(" & ".join(cells) + " \\\\")
        open(T("tab_k.tex"), "w").write("\n".join(rows) + "\n")
        mac("ksSpanMax", f"{int(ks.span_tgt_max.max())}")
        mac("ksSpanSMax", f"{int(ks[ks['mode'] == 'scaled'].span_tgt_max.max())}")
        mac("ksSpanFMax", f"{int(ks[ks['mode'] == 'fixed'].span_tgt_max.max())}")
        mac("ksInclMin", f"{100 * ks.tgt_included.min():.0f}")
    # ---------------- the implementation: primitive costs, emulation and socket runs
    if os.path.exists(os.path.join(a.inp, "bench_rust.csv")):
        bg = I("bench_rust.csv")
        gv = lambda prim, q=1: float(bg[(bg.primitive == prim) & (bg.q == q)].median_us.iloc[0])
        mac("implSign", f"{gv('bls_sign') / 1000:.2f}")
        mac("implVerify", f"{gv('bls_verify') / 1000:.2f}")
        mac("implFavS", f"{gv('bls_verify_common', 22) / 1000:.2f}")
        mac("implFavL", f"{gv('bls_verify_common', 86) / 1000:.2f}")
        mac("implDistS", f"{gv('bls_verify_distinct', 22) / 1000:.1f}")
        mac("implDistL", f"{gv('bls_verify_distinct', 86) / 1000:.1f}")
        mac("implRecoverUs", f"{gv('secp256k1_recover'):.0f}")
        mac("implOrderUs", f"{gv('order_per_tx', 72900):.2f}")
        mac("implHashUs", f"{gv('sha256_64KiB'):.0f}")
    _nvb = os.path.join(a.inp, "bench_newview.txt")
    if os.path.exists(_nvb):
        # verification of a view-change proposal for n = 32 (the test new_view_batch of chronoseq-core, five runs)
        import re
        _rows = [m.groups() for m in (re.search(r"batched_proposal=([\d.]+),one_by_one_viewchanges=([\d.]+)", l)
                                      for l in open(_nvb)) if m]
        mac("nvBatchMs", f"{np.median([float(r[0]) for r in _rows]):.0f}")
        mac("nvSingleMs", f"{np.median([float(r[1]) for r in _rows]):.0f}")
    ed = os.path.join(a.inp, "emu")
    E = lambda f: pd.read_csv(os.path.join(ed, f))
    have = lambda f: os.path.exists(os.path.join(ed, f))
    NT = ((8, "A"), (16, "B"), (32, "C"), (64, "D"), (128, "E"))
    if have("validate_n_runs.csv"):
        vn = E("validate_n_runs.csv")
        rows, diffs, fdiffs = [], [], []
        for n, nt in NT:
            sim = lat[(lat.system == "ChronoSeq-fast") & (lat.n == n)]
            g = {m: vn[(vn["mode"] == m) & (vn.n == n)] for m in ("ideal", "ctrl", "full")}
            ms, mi, mf = mci(sim.p50)[0], mci(g["ideal"].p50)[0], mci(g["full"].p50)[0]
            diffs.append(abs(mi - ms) / ms)
            fdiffs.append(abs(mf - ms) / ms)
            rows.append(" & ".join([str(n), f"{ms * 1000:.0f}", f"{mi * 1000:.0f}", f"{mf * 1000:.0f}",
                                    f"{mci(g['full'].p99)[0] * 1000:.0f}", f"{100 * mci(g['full'].ctrl_share)[0]:.2f}",
                                    f"{mci(g['full'].cores_mean)[0]:.1f}"]) + " \\\\")
            mac(f"emuIdeal{nt}", f"{mi:.2f}")
            mac(f"emuFull{nt}", f"{mf:.2f}")
            mac(f"emuFullP{nt}", f"{mci(g['full'].p99)[0]:.2f}")
            mac(f"emuCtrl{nt}", f"{100 * mci(g['full'].ctrl_share)[0]:.2f}")
            mac(f"emuCtrlMax{nt}", f"{np.ceil(1e4 * g['full'].ctrl_max_share.max() - 1e-9) / 100:.2f}")
            mac(f"emuCores{nt}", f"{mci(g['full'].cores_mean)[0]:.1f}")
            mac(f"emuCi{nt}", f"{mci(g['ideal'].cut_interval)[0] * 1000:.0f}")
        open(T("tab_val.tex"), "w").write("\n".join(rows) + "\n")
        # "at most" claims are rounded up
        mac("valDiffMax", f"{np.ceil(1000 * max(diffs) - 1e-9) / 10:.1f}")
        # the full emulation (control bytes, CPU, random leader permutation) against the simulator
        mac("valFullDiffMax", f"{np.ceil(100 * max(fdiffs) - 1e-9):.0f}")
        mac("emuVdfConc", f"{int(vn[(vn['mode'] == 'full') & (vn.n == 32)].vdf_max.max())}")
        mac("emuVdfConcMax", f"{int(vn[vn['mode'] == 'full'].vdf_max.max())}")
        mac("emuValRuns", f"{len(vn)}")
        mac("emuValBad", f"{int(vn.mismatch.sum() + (vn.included < 1).sum() + vn.view_epochs.sum())}")
        full32 = vn[(vn['mode'] == 'full') & (vn.n == 32)]
        mac("emuLaneMB", f"{mci(full32.lane_MBps)[0]:.2f}")
        mac("emuAgreeMB", f"{mci(full32.agree_MBps)[0]:.2f}")
    if have("validate_load_runs.csv"):
        vl = E("validate_load_runs.csv")
        ldc = ld[ld.system == "ChronoSeq"]
        diffs, fdiffs, rows = [], [], []
        for load in sorted(vl.load.unique()):
            gi = vl[(vl["mode"] == "ideal") & (vl.load == load)]
            gf = vl[(vl["mode"] == "full") & (vl.load == load)]
            sm = mci(ldc[ldc.load == load].p50)[0]
            diffs.append(abs(mci(gi.p50)[0] - sm) / sm)
            fdiffs.append(abs(mci(gf.p50)[0] - sm) / sm)
            rows.append(dict(load_k=load / 1000, p50=1000 * mci(gf.p50)[0], p99=1000 * mci(gf.p99)[0],
                             p50_ideal=1000 * mci(gi.p50)[0], sim_p50=1000 * sm))
        os.makedirs(os.path.join(a.out, "data"), exist_ok=True)
        pd.DataFrame(rows).round(1).to_csv(os.path.join(a.out, "data", "load_emu.csv"), index=False)
        mac("valLoadDiffMax", f"{np.ceil(1000 * max(diffs) - 1e-9) / 10:.1f}")
        mac("valLoadFullDiffMax", f"{np.ceil(100 * max(fdiffs) - 1e-9):.0f}")
        for load, lt in ((200000, "A"), (225000, "B")):
            gi = vl[(vl["mode"] == "ideal") & (vl.load == load)]
            gf = vl[(vl["mode"] == "full") & (vl.load == load)]
            mac(f"emuLoadIdeal{lt}", f"{mci(gi.p50)[0]:.2f}")
            mac(f"emuLoadIdealP{lt}", f"{mci(gi.p99)[0]:.2f}")
            mac(f"emuLoadFull{lt}", f"{mci(gf.p50)[0]:.2f}")
            mac(f"emuLoadFullP{lt}", f"{mci(gf.p99)[0]:.2f}")
            mac(f"emuLoadCores{lt}", f"{mci(gf.cores_mean)[0]:.1f}")
            mac(f"emuLoadCoresMax{lt}", f"{gf.cores_max.max():.1f}")
        fl = vl[vl["mode"] == "full"]
        mac("emuLoadVc", f"{int(fl.view_epochs.sum())}")
        mac("emuLoadBad", f"{int(fl.mismatch.sum() + (fl.included < 1).sum())}")
    if have("novdf_runs.csv"):
        nv = E("novdf_runs.csv")
        v1, v0 = mci(nv[nv["mode"] == "vdf"].p50)[0], mci(nv[nv["mode"] == "hash"].p50)[0]
        mac("emuWithVdf", f"{v1:.2f}")
        mac("emuNoVdf", f"{v0:.2f}")
        mac("emuVdfCost", f"{v1 - v0:.2f}")
    if have("byz_withhold_runs.csv"):
        bw = E("byz_withhold_runs.csv")
        for f, ft in ((0, "Z"), (1, "A"), (4, "B"), (7, "C"), (10, "D")):
            g = bw[bw.f == f]
            mac(f"emuWhPfifty{ft}", f"{mci(g.p50)[0]:.2f}")
            mac(f"emuWhPnine{ft}", f"{mci(g.p99)[0]:.2f}")
            mac(f"emuWhVc{ft}", f"{100 * mci(g.view_epochs / g.epochs)[0]:.0f}")
        mac("emuWhBad", f"{int(bw.mismatch.sum() + (bw.included < 1).sum())}")
        mac("emuWhRuns", f"{len(bw)}")
    if have("byz_equivocate_runs.csv"):
        be = E("byz_equivocate_runs.csv")
        mac("emuEqRuns", f"{len(be)}")
        mac("emuEqSeen", f"{int(be.equivocations.sum())}")
        mac("emuEqEpochs", f"{int(be.epochs.sum()):,}".replace(",", "{,}"))
        mac("emuEqBad", f"{int(be.mismatch.sum() + (be.included < 1).sum())}")
        mac("emuEqVc", f"{100 * be.view_epochs.sum() / be.epochs.sum():.0f}")
    if have("byz_hide_runs.csv"):
        bh = E("byz_hide_runs.csv")
        mac("emuHideRuns", f"{len(bh)}")
        mac("emuHideHidden", f"{int(bh.hidden.sum()):,}".replace(",", "{,}"))
        mac("emuHideLag", f"{int(bh.lag_endorses.sum()):,}".replace(",", "{,}"))
        mac("emuHideVc", f"{int(bh.view_epochs.sum())}")
        mac("emuHideBad", f"{int(bh.mismatch.sum() + (bh.included < 1).sum())}")
    if have("byz_veto_runs.csv"):
        bv = E("byz_veto_runs.csv").fillna(0)
        rows = []

        def share(g, r):
            good = g[f"good_r{r}"].sum() if f"good_r{r}" in g else 0
            tot = g[f"epochs_r{r}"].sum() if f"epochs_r{r}" in g else 0
            pr = good / max(1, tot)
            # 95% interval of a binomial share: the seeds of different epochs are independent
            return pr, 1.96 * np.sqrt(pr * (1 - pr) / max(1, tot)), int(tot)

        for ex, lab, tag in (("A=0.5", "0.5", "Half"), ("A=1", "1", "One"), ("A=2", "2", "Two"), ("A=4", "4", "Four"),
                             ("A=1e+09", "hash seed", "Inf")):
            cells = [lab]
            for fb, ft in ((10, ""), (4, "Few")):
                g = bv[(bv.extra == ex) & (bv.f == fb)]
                for r, rt_ in ((0, "Zero"), (1, "One"), (2, "Two")):
                    pr, hw, tot = share(g, r)
                    mac(f"veto{tag}R{rt_}{ft}", f"{pr:.2f}")
                    mac(f"veto{tag}N{rt_}{ft}", f"{tot}")
                    mac(f"veto{tag}Hw{rt_}{ft}", f"{hw:.2f}")
                    mac(f"veto{tag}Ci{rt_}{ft}", f"{pr:.2f}" + ("$\\pm$" + f"{hw:.2f}"[1:] if hw >= 0.005 else ""))
                    if fb == 10:
                        cells.append(f"{pr:.2f}" + ("$\\pm$" + f"{hw:.2f}"[1:] if hw >= 0.005 else ""))
            rows.append(" & ".join(cells) + " \\\\")
        open(T("tab_veto.tex"), "w").write("\n".join(rows) + "\n")
        mac("vetoRuns", f"{len(bv)}")
        mac("vetoSeeds", f"{bv.seed.nunique()}")
        mac("vetoBad", f"{int(bv.mismatch.sum() + (bv.included < 1).sum())}")
        mac("vetoEpochs", f"{int(bv.epochs.sum()):,}".replace(",", "{,}"))
        # epochs that finalized later than their first view with an honest leader
        _late = int(sum(bv[c].sum() for c in bv.columns if c.startswith('late_r')))
        mac("vetoLate", f"{_late}")
        mac("vetoLateText", "no" if _late == 0 else f"{_late}")
        # epochs led by a coalition that is faster than the delay tolerates (A = 4) or sees a hash seed
        _fast = bv[bv.extra.isin(["A=4", "A=1e+09"]) & (bv.f == 10)]
        _fs = min(share(_fast[_fast.extra == ex], r)[0] for ex in ("A=4", "A=1e+09") for r in (1, 2))
        mac("vetoFastText", "all" if _fs == 1 else f"{_fs:.2f} of the")
    if have("hetero_runs.csv"):
        he = E("hetero_runs.csv")
        rows = []
        for slow, st in ((0, "Z"), (5, "A"), (10, "B"), (11, "C"), (16, "D")):
            cells = [str(slow)]
            for load, lt in ((20000, "Lo"), (50000, "Hi")):
                g = he[(he.slow == slow) & (he.load == load)]
                fp, sp = mci(g.fast_p50)[0], (mci(g.slow_p50)[0] if slow else np.nan)
                f9 = mci(g.fast_p99)[0]
                show = lambda x: "--" if not np.isfinite(x) else (f"{x:.2f}" if x < 20 else "$>$20")
                cells += [show(fp), show(f9), show(sp) if slow else "--"]
                mac(f"hetFast{lt}{st}", show(fp))
                mac(f"hetFastP{lt}{st}", show(f9))
                mac(f"hetSlow{lt}{st}", show(sp) if slow else "--")
                mac(f"hetIncl{lt}{st}", f"{100 * mci(g.included)[0]:.0f}")
                if "fast_incl" in g:
                    mac(f"hetFastIncl{lt}{st}", f"{100 * mci(g.fast_incl)[0]:.0f}")
                if "slow_incl" in g and slow:
                    mac(f"hetSlowIncl{lt}{st}", f"{100 * mci(g.slow_incl)[0]:.0f}")
            rows.append(" & ".join(cells) + " \\\\")
        open(T("tab_het.tex"), "w").write("\n".join(rows) + "\n")
        mac("hetBad", f"{int(he.mismatch.sum())}")
    if have("delayscale_runs.csv"):
        ds = E("delayscale_runs.csv")
        for sc, st in ((0.1, "A"), (0.25, "B"), (0.5, "C"), (1.0, "D"), (2.0, "E")):
            g = ds[np.isclose(ds.scale, sc)]
            mac(f"dsCi{st}", f"{mci(g.cut_interval)[0] * 1000:.0f}")
            mac(f"dsP{st}", f"{mci(g.p50)[0]:.2f}")
        mac("dsBad", f"{int(ds.mismatch.sum() + (ds.included < 1).sum() + ds.view_epochs.sum())}")
    if have("local_runs.csv") and os.path.exists(os.path.join(a.inp, "local", "local_runs.csv")):
        le = E("local_runs.csv")
        lo = pd.read_csv(os.path.join(a.inp, "local", "local_runs.csv"))
        for n, nt, pre in ((4, "A", "A_"), (8, "B", "B_")):
            ge, gs = le[le.n == n], lo[lo.run.str.startswith(pre)]
            mac(f"locEmuP{nt}", f"{mci(ge.p50)[0]:.2f}")
            mac(f"locEmuPn{nt}", f"{mci(ge.p99)[0]:.2f}")
            mac(f"locEmuCi{nt}", f"{mci(ge.cut_interval)[0] * 1000:.0f}")
            mac(f"locEmuCores{nt}", f"{mci(ge.cores_mean)[0]:.2f}")
            mac(f"locEmuCtrl{nt}", f"{1000 * mci(ge.lane_MBps + ge.agree_MBps)[0]:.1f}")
            mac(f"locSockP{nt}", f"{gs.p50.mean():.2f}")
            mac(f"locSockPn{nt}", f"{gs.p99.mean():.2f}")
            mac(f"locSockCi{nt}", f"{gs.cut_interval.mean() * 1000:.0f}")
            mac(f"locSockCores{nt}", f"{gs.cpu_cores_mean.mean():.2f}")
            mac(f"locSockCtrl{nt}", f"{(gs.sent_lane_kBps + gs.sent_agree_kBps).mean():.1f}")
        ab = lo[lo.run.str.startswith(("A_", "B_"))]
        mac("locRuns", f"{len(ab)}")
        mac("locTx", f"{int(ab.sent.sum()):,}".replace(",", "{,}"))
        mac("locBad", f"{int(ab.disagreements.sum() + (ab.sent - ab.receipts).sum() + ab.view_change_epochs.sum())}")
        ch = lo[lo.run.str.startswith("C_")].iloc[0]
        mac("locChiaEpochs", f"{int(ch.epochs_sequenced)}")
        mac("locChiaEvals", f"{int(ch.vdf_evaluations)}")
        mac("locChiaProofs", f"{int(ch.vdf_proofs_valid)}")
        mac("locChiaBad", f"{int(ch.disagreements + ch.sent - ch.receipts)}")
        cr = lo[lo.run.str.startswith("D_")]
        if len(cr):
            # one of four processes killed: epochs that the other three finalized afterwards
            c0 = cr.iloc[0]
            mac("locCrashAt", f"{c0.crash_at:g}")
            mac("locCrashEpochs", f"{int(c0.epochs_after_crash)}")
            mac("locCrashVc", f"{int(c0.view_change_epochs_after_crash)}")
            mac("locCrashVcBefore", f"{int(c0.view_change_epochs - c0.view_change_epochs_after_crash)}")
            mac("locCrashSent", f"{int(c0.live_sent):,}".replace(",", "{,}"))
            mac("locCrashBad", f"{int(c0.disagreements + c0.live_sent - c0.live_receipts)}")
            mac("locCrashP", f"{c0.p50:.2f}")
    _aws = os.path.join(a.inp, "aws", "aws_runs.csv")
    if os.path.exists(_aws):
        aw = pd.read_csv(_aws)
        aw = aw[aw.vdf == "chia"] if (aw.vdf == "chia").any() else aw
        top = aw[aw.rate == aw.rate.max()]
        n_aws = int(top.n.iloc[0])
        mac("awsN", f"{n_aws}")
        mac("awsRate", f"{top.rate.iloc[0] / 1000:g}k")
        mac("awsP", f"{top.p50.mean():.2f}")
        mac("awsPn", f"{top.p99.mean():.2f}")
        mac("awsCores", f"{top.cpu_cores_mean.mean():.1f}")
        mac("awsBad", f"{int(aw.disagreements.sum() + (aw.sent - aw.receipts).sum())}")
        # the emulation of the same committee size at 20k tx/s (results/emu/validate_n_runs.csv)
        if have("validate_n_runs.csv"):
            er = E("validate_n_runs.csv")
            er = er[(er["mode"] == "full") & (er.n == n_aws)]
            if len(er):
                mac("awsEmuP", f"{er.p50.mean():.2f}")
                mac("awsEmuPn", f"{er.p99.mean():.2f}")
    with open(os.path.join(a.out, "numbers.tex"), "w") as fh:
        fh.write("% generated by sim/paper_tables.py from raw per-seed results -- do not edit\n")
        for k, v in sorted(macros.items()):
            fh.write(f"\\newcommand{{\\{k}}}{{{v}}}\n")
    print(f"wrote {len(macros)} macros and tables to {a.out}")


if __name__ == "__main__":
    main()
