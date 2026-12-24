"""Emit the open line used by the EffectSTM polymer example in Kappa syntax."""

import sys

size = int(sys.argv[1]) if len(sys.argv) > 1 else 257
if size < 2:
    sys.exit("Require at least two monomers")

print("""// prev/next fix the candidate pairs. Only r/l links are polymer bonds.
%agent: M(prev,next,l,r)
'form' M(next[1],r[.]), M(prev[1],l[.]) -> M(next[1],r[2]), M(prev[1],l[2]) @ 3
'cut'  M(next[1],r[2]), M(prev[1],l[2]) -> M(next[1],r[.]), M(prev[1],l[.]) @ 1
%obs: 'events' [E]
%obs: 'bonds' |M(r[_])|
%obs: 'left' |M(l[_])|
""")
sites = [
    f"M(prev[{i or '.'}],next[{i + 1 if i + 1 < size else '.'}],l[.],r[.])"
    for i in range(size)
]
print("%init: 1 " + ",".join(sites))
