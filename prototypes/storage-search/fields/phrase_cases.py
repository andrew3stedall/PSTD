"""Exhaustive reference examples for planning, independent of Rust."""
from itertools import groupby
import unicodedata as ud

def normal(s):
    folded = ud.normalize("NFC", s).casefold()
    return " ".join(ud.normalize("NFC", folded).split())

def word(c):
    return ud.category(c)[0] in "LMN"

def words(s):
    return ["".join(g) for flag, g in groupby(normal(s), word) if flag]

def matches(mode, query, text, gap=0):
    if not query.strip():
        raise ValueError("empty clause")
    if mode == "literal":
        return query in text
    if mode == "phrase":
        q, s = normal(query), normal(text)
        for i in range(len(s)-len(q)+1):
            j = i + len(q)
            if not s.startswith(q, i):
                continue
            if i and word(q[0]) and word(s[i-1]):
                continue
            if j < len(s) and word(q[-1]) and word(s[j]):
                continue
            return True
        return False
    q, s = words(query), words(text)
    if not q:
        raise ValueError("no words")
    if mode == "broad":
        # English fixture only, not a production lemmatiser.
        lemma = {"approved":"approve","approves":"approve","approving":"approve"}
        return {lemma.get(t,t) for t in q} <= {lemma.get(t,t) for t in s}
    if mode != "ordered" or gap < 0:
        raise ValueError("invalid clause")
    for i, token in enumerate(s):
        if token != q[0]:
            continue
        pos = i
        for term in q[1:]:
            try:
                pos = s.index(term, pos+1)
            except ValueError:
                break
        else:
            if pos-i+1-len(q) <= gap:
                return True
    return False

# Outer list separates sources. Inner lists contain contiguous chunks.
cases = [
 ("phrase","net revenue",[["NET\n  revenue"]],0,True),
 ("phrase","net revenue",[["revenue net"]],0,False),
 ("phrase","net revenue",[["net annual revenue"]],0,False),
 ("phrase","net revenue",[["net, revenue"]],0,False),
 ("phrase","net revenue",[["net rev","enue"]],0,True),
 ("phrase","net revenue",[["net "],["revenue"]],0,False),
 ("phrase","net revenue",[["net revenues"]],0,False),
 ("phrase","to be",[["to really be"]],0,False),
 ("phrase","to be",[["to be or not to be"]],0,True),
 ("phrase","do not pay",[["do pay"]],0,False),
 ("phrase","C++",[["C"]],0,False),
 ("phrase","++",[["C++"]],0,True),
 ("phrase","go go",[["go"]],0,False),
 ("phrase","café",[["CAFE","\u0301"]],0,True),
 ("phrase","cafe",[["café"]],0,False),
 ("phrase","STRASSE",[["Straße"]],0,True),
 ("phrase","can't",[["can’t"]],0,False),
 ("literal","cat",[["bobcat"]],0,True),
 ("phrase","cat",[["bobcat"]],0,False),
 ("literal","cat",[["Cat"]],0,False),
 ("literal","net revenue",[["net  revenue"]],0,False),
 ("ordered","net revenue",[["net-revenue"]],0,True),
 ("ordered","net revenue",[["net annual revenue"]],1,True),
 ("ordered","net revenue",[["revenue annual net"]],1,False),
 ("ordered","a b c",[["a one b two c"]],1,False),
 ("ordered","a b c",[["a one b two c"]],2,True),
 ("ordered","a a",[["a"]],2,False),
 ("phrase","approve payment",[["approved payment"]],0,False),
 ("broad","approve payment",[["payment approved"]],0,True),
]
if __name__ == "__main__":
    for mode,q,sources,gap,expected in cases:
        if any(matches(mode,q,"".join(src),gap) for src in sources) != expected:
            raise AssertionError((mode,q,sources))
    print(len(cases), "cases passed, Unicode", ud.unidata_version)
