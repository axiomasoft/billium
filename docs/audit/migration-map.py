import subprocess,re,csv,collections
refs=['4672f909530eeafea656f40dc4a3184c04bd7b7a','4eec4883148da97310d3c8186dc9558a10386b9a']
def source(ref):
 ps=subprocess.check_output(['git','ls-tree','-r','--name-only',ref,'packages/core/database/migrations'],text=True).splitlines()
 return {p:subprocess.check_output(['git','show',f'{ref}:{p}'],text=True) for p in ps if p.endswith('.php')}
local,remote=map(source,refs)
# names are SQL and PHP textual references; names are not proof of semantic equivalence
pat=re.compile(r'(?i)\b(?:public\.)?(billium_[a-z0-9_]+)\b')
def objs(s):return set(x.lower() for x in pat.findall(s))
rnames={p:objs(s) for p,s in remote.items()}
with open('/tmp/billium-migration-map.tsv','w',newline='') as f:
 w=csv.writer(f,delimiter='\t');w.writerow(['local_path','local_names','candidate_remote_path','shared_name_count','shared_names','match_type'])
 for p,s in local.items():
  names=objs(s); matches=sorted(((len(names & n),q,names & n) for q,n in rnames.items() if names & n),reverse=True)
  if not matches:w.writerow([p,len(names),'',0,'','HEURISTIC_NO_CANDIDATE'])
  for count,q,shared in matches:w.writerow([p,len(names),q,count,','.join(sorted(shared)),'HEURISTIC_REFERENCE_OVERLAP_NOT_EQUIVALENCE'])
print('local migrations',len(local),'remote migrations',len(remote),'candidates',sum(1 for p,s in local.items() if any(objs(s)&n for n in rnames.values())))
