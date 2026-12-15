"""Execute the relational checks offline. This does not emulate Snowflake CDC."""
from pathlib import Path
import re
import duckdb

root = Path(__file__).parent
db = duckdb.connect()
ddl = (root / "00_install.sql").read_text()
for name in ("mail_fragment", "events", "revisions"):
    sql = re.search(r"CREATE TABLE " + name + r" \(.*?\);", ddl, re.S)[0]
    db.execute(sql.replace("NUMBER(", "DECIMAL("))
views = (root / "01_views.sql").read_text()
sql = views[views.index("CREATE VIEW v_export"):views.index("CREATE VIEW v_queue")]
db.execute(sql.replace("IFF(", "IF(").replace("BITAND(HASH(e.msg_key),2147483647)", "(HASH(e.msg_key) & 2147483647)"))

def event(key, op="INSERT", rev="2", sources=1, fragments=2):
    db.execute("insert into events values ('b',?,?,?,'L','s',1,'a','b',?,?)",
               [op,key,rev,sources,fragments])

def parts(key, ordinals, total=2):
    for i in ordinals:
        db.execute("insert into mail_fragment values (?, '2','L','body',?,?, 'x')",
                   [key,i,total])

for key in ("update","removed","existing"):
    db.execute("insert into revisions values (?, '1','s','L','old',NULL)",[key])
event("update","DELETE","1")
event("update")
parts("update",[0,1])
event("empty",sources=0,fragments=0)
event("removed","DELETE","1")
assert db.execute("select count(*) from v_export").fetchone()[0]==5
assert not db.execute("select * from v_errors").fetchall()
event("existing")
parts("existing",[0,1])
event("unknown","DELETE")
event("missing")
event("gap")
parts("gap",[0,2])
event("duplicate")
parts("duplicate",[0,0])
event("wrong")
parts("wrong",[0,1],3)
event("reused","DELETE")
event("reused")
parts("reused",[0,1])
event("double","DELETE","1")
event("double","DELETE","2")
bad = {r[0] for r in db.execute("select msg_key from v_errors").fetchall()}
assert bad == {"existing","unknown","gap","missing","duplicate","wrong","reused","double"},bad
print("PASS: valid replacement, empty message, deletion and eight malformed cases")

