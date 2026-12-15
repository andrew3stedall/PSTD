"""Run after cargo build. No external services or packages required."""
import json
import subprocess
import sys
import tempfile
from pathlib import Path

exe = sys.argv[1] if len(sys.argv)>1 else "target/debug/storage-search"

def run(*args, fails=False):
    p = subprocess.run([exe, *args], capture_output=True, text=True)
    assert (p.returncode != 0) == fails, (args, p.stderr)
    if fails:
        assert not p.stdout
    elif p.stdout:
        return json.loads(p.stdout)

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    idx = root/"index"
    run("build", "sample.ndjson", idx)
    for mode, keys in [("and",["m3","m2","m1"]),("phrase",["m2","m1"]),("attached",["m3","m2"])]:
        result=run(mode,idx,"CONTRACT termination")
        assert [h["key"] for h in result["hits"]]==keys
        assert result["stats"]["positions"]==(2 if mode=="phrase" else 0)
    assert not run("and",idx,"missing")["hits"]
    run("build","sample.ndjson",idx,fails=True)
    with (idx/"data").open("r+b") as f:
        f.seek(-1, 2)
        f.write(b"!")
    run("and",idx,"board",fails=True)
    bad=root/"bad"
    bad.write_text(Path("sample.ndjson").read_text().replace('[1,"nation','[2,"nation'))
    run("build",bad,root/"invalid",fails=True)
    assert not (root/"invalid"/"v1").exists()
    big=root/"many"
    with big.open("w") as f:
        for i in range(65537):
            subject="common common" if i%2==0 else "common"
            if i>=65535: subject+=" rollover"
            print(json.dumps(dict(key=str(i),sent=-i,subject=subject,sender="",sources=[])),file=f)
    run("build",big,root/"dense")
    result=run("phrase",root/"dense","common common")
    assert [h["key"] for h in result["hits"]]==list(map(str, range(0,100,2)))
    assert result["stats"]["segments"]==1 and result["stats"]["dense"]>0
    assert result["stats"]["positions"]==1 and result["stats"]["reads"]<=8
    print("PASS",result["stats"])
    result=run("phrase",root/"dense","common rollover")
    assert [h["key"] for h in result["hits"]]==["65535","65536"]
    assert result["stats"]["segments"]==2
    bad.write_text("\n".join(reversed(Path("sample.ndjson").read_text().splitlines())))
    run("build",bad,root/"unsorted",fails=True)
    if "--stress" in sys.argv:
        with big.open("w") as f:
            for i in range(65536):
                print(json.dumps(dict(key=str(i),sent=-i,subject="alpha beta "*80,
                                      sender="",sources=[])),file=f)
        run("build",big,root/"stress")
        result=run("phrase",root/"stress","alpha beta")
        assert [h["key"] for h in result["hits"]]==list(map(str,range(50)))
        assert result["stats"]["positions"]==2
        print("Stress PASS",result["stats"])
