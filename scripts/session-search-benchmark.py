"""Candidate benchmark: python scripts/session-search-benchmark.py"""

import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
PALETTE = Path("desktop/components/CommandPaletteDialog.tsx")
BASELINE = "ad9a2c1852066a5a732c6218a7a5a153635169da"


def seed(directory):
    repo = directory / "session-search-fixture"
    subprocess.run(["git", "init", "-q", "-b", "main", repo], check=True)
    subprocess.run(["git", "-C", repo, "-c", "user.name=Fixture", "-c",
                    "user.email=fixture@example.invalid", "commit", "-qm", "fixture", "--allow-empty"], check=True)
    root = repo.resolve().as_posix()
    with sqlite3.connect(directory / "workbench.sqlite") as db:
        sql = ROOT / "ext/workbench-native/src"
        for script in ("schema.sql", "remote_schema.sql", "candidate_review.sql", "repo/build/schema.sql"):
            db.executescript((sql / script).read_text(encoding="utf-8"))
        db.execute("PRAGMA user_version=121")
        db.execute("INSERT INTO projects VALUES(?)", (root,))
        db.execute("INSERT INTO listed_projects VALUES(?)", (root,))
        for i in range(241):
            sid = str(i)
            db.execute("INSERT INTO sessions(id,root,goal,branch,base) VALUES(?,?,?,'main','base')",
                       (sid, root, f"会话 {i:03}"))
            mark = "甲乙丙丁戊己"[i % 6] if i < 240 else "末"
            for j in range(24):
                body = f"第 {j} 条记录 " + "内容片段 " * 20
                if j == 3:
                    body += "早期回执"
                if j == 9:
                    body += f" ```code``` 命中{mark}"
                if j == 23:
                    body += " 最后更新"
                db.execute("INSERT INTO messages(requirement,role,content) VALUES(?,'user',?)", (sid, body))


def entry(directory, mode, source):
    # Expose the complete displayed list on demand, outside the timed interval.
    marker = "  function handleSelect(id:string){"
    assert source.count(marker) == 1
    source = source.replace(marker, """
  host.on('inspect',()=>{
    const {items,meta}=built();
    void Storage.setItem('rows',JSON.stringify({query:query(),category:category(),nativeReads,rows:items.filter(i=>meta.get(i.id)?.kind==='session').map(i=>{
      const m=meta.get(i.id)!;
      return [i.id,m.title,m.subtitle,m.badge];
    })}));
  });
""" + marker)
    setup = ""
    if mode == "grouped":
        setup = "store.searchSessions=async params=>searchSnapshotSessions(store.snapshots(),params);"
    if mode == "rust":
        setup = """
  const native=store.searchSessions;
  store.searchSessions=async(params,abort)=>{
    try{const rows=await native(params,abort);nativeReads++;return rows;}
    catch(e){if(!abort.aborted)await Storage.setItem('nativeFailure',String(e));throw e;}
  };
"""
    source = source.replace("from './RepoSidebar'", "from '../components/RepoSidebar'")
    source += """
import {mount,host,Storage} from 'nsh';
import {Window} from 'nsh/desktop';
import {desktopRequest} from '../client';
import {createRepoStore} from '../store/repoStore';
let nativeReads=0;
mount(()=>{
  const store=createRepoStore({request:desktopRequest});
""" + setup + """
  return <Window id="main" title="Search"><CommandPaletteDialog
    open={()=>!!store.snapshot()} onClose={()=>{}} repo={()=>store} actions={()=>[]} width={()=>1000}/></Window>;
});
"""
    (directory / f"{mode}.tsx").write_text(source, encoding="utf-8")


def main():
    baseline = subprocess.check_output(["git", "cat-file", "blob", BASELINE], cwd=ROOT).decode()
    current = (ROOT / PALETTE).read_text(encoding="utf-8")
    with tempfile.TemporaryDirectory() as state, tempfile.TemporaryDirectory(dir=ROOT / "desktop") as entries:
        directory = Path(entries)
        seed(Path(state))
        for mode in ("original", "grouped", "rust"):
            entry(directory, mode, baseline if mode == "original" else current)
        suite = directory / "search.test.ts"
        suite.write_bytes((ROOT / "scripts/session-search.bench.ts").read_bytes())
        subprocess.run(["nsh", "test", suite.relative_to(ROOT).as_posix()], cwd=ROOT,
                       env={**os.environ, "WORKBENCH_STATE": state}, check=True)


if __name__ == "__main__":
    main()
