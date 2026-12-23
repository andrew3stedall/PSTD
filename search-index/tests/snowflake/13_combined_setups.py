"""Print the SQL that compares nodes and volumes for the combined searches on the kept 45M index.

    python3 13_combined_setups.py '30 21 22 12 *' HS_30K HM_MEM > start.sql

    FIND_ALL='--each;5' python3 13_combined_setups.py '30 21 22 12 *' S_30K > start.sql

FIND_ALL holds options of `find_all.py`, which then runs instead of the searches at fixed rates, or before those that
RATES=5 names. The first argument is the UTC cron time at which a task suspends each pool. Each setup NAME gets a service,
a pool and a task; when its log line "finished" appears, drop PSTD_T_NAME and PSTD_T_STOP_NAME, since the
volume is billed until then. The stage is only read. Results: docs/operations/search-index-45m-combined.md.
"""
import os
import sys
# name: family, IOPS, MiB/s, preload, cpu request/limit, memory request/limit GiB
SETUPS={
"S_10K":("CPU_X64_S",10000,1000,"0",(1.5,3),(7,8)),
"S_30K":("CPU_X64_S",30000,1000,"0",(1.5,3),(7,8)),
"M_80K":("CPU_X64_M",80000,2000,"0",(4,6),(18,22)),
"SL_80K":("CPU_X64_SL",80000,2000,"40000",(10,14),(46,50)),
"HS_10K":("HIGHMEM_X64_S",10000,1000,"40000",(4,6),(46,50)),
"HS_30K":("HIGHMEM_X64_S",30000,1000,"40000",(4,6),(46,50)),
"HM_MEM":("HIGHMEM_X64_M",5000,1200,"all",(20,26),(210,222)),
"M_40K":("CPU_X64_M",40000,1000,"0",(4,6),(18,22)),
"HS_40K":("HIGHMEM_X64_S",40000,1000,"40000",(4,6),(46,50)),
"L_80K":("CPU_X64_L",80000,2000,"90000",(20,26),(90,104)),
}
cron,names=sys.argv[1],sys.argv[2:]
find,rates=os.environ.get("FIND_ALL",""),os.environ.get("RATES","")
print("USE SCHEMA MAIL_SEARCH.IDX;\nUSE WAREHOUSE PSTD_SEARCH_WH;")
for n in names:
    print(f"CREATE COMPUTE POOL PSTD_T_{n} MIN_NODES = 1 MAX_NODES = 1 INSTANCE_FAMILY = {SETUPS[n][0]} AUTO_RESUME = TRUE INITIALLY_SUSPENDED = TRUE AUTO_SUSPEND_SECS = 300;")
for n in names:
    print(f"CREATE TASK PSTD_T_STOP_{n} WAREHOUSE = PSTD_SEARCH_WH SCHEDULE = 'USING CRON {cron} UTC' AS ALTER COMPUTE POOL PSTD_T_{n} SUSPEND;\nALTER TASK PSTD_T_STOP_{n} RESUME;")
for n in names:
    fam,iops,mb,pre,cpu,mem=SETUPS[n]
    w=lambda r,s,u:f"{n}:pairs:{r}:{s}:{u}:{pre}"
    every=[w(1,55,0),w(5,120,5),w(10,60,5),w(25,60,5),w(50,60,5)]
    # RATES picks some of these, and FIND_ALL alone none.
    runs=",".join(r for r in every if r.split(":")[2] in rates.split(",") or not find and not rates)
    options=find and find+f";--serve;--read-budget-mib 1024 --preload-mib {0 if pre=='all' else pre}"+";--keep-cache"*(pre=="all")
    print(f"""CREATE SERVICE MAIL_SEARCH.IDX.PSTD_T_{n} IN COMPUTE POOL PSTD_T_{n} MIN_INSTANCES = 1 MAX_INSTANCES = 1 FROM SPECIFICATION $$
spec:
  containers:
  - name: bench
    image: /mail_search/idx/bench_images/mail-index-bench:19
    command: ["python3", "-u", "/bench/tests/compare_index.py", "serve", "/stage", "/disk"]
    env:
      COPY_THREADS: "16"
      LOAD_THREADS: "32"
      MIX: "advanced"
      STOP_P50_MS: "2000"
      FIND_ALL: "{options}"
      RUNS: "{runs}"
    resources:
      requests: {{cpu: {cpu[0]}, memory: {mem[0]}Gi}}
      limits: {{cpu: {cpu[1]}, memory: {mem[1]}Gi}}
    volumeMounts:
    - {{name: stage, mountPath: /stage}}
    - {{name: disk, mountPath: /disk}}
  volumes:
  - name: stage
    source: stage
    stageConfig:
      name: "@MAIL_SEARCH.IDX.INDEX_LARGE_PARTS"
      metadataCache: 1h
      resources:
        requests: {{cpu: 0.5, memory: 1Gi}}
        limits: {{cpu: 2, memory: 2Gi}}
  - name: disk
    source: block
    size: 300Gi
    blockConfig: {{iops: {iops}, throughput: {mb}, snapshotOnDelete: false}}
$$;""")
