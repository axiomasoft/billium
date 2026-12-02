import re,csv
from pathlib import Path
root=Path(__file__).parent
p=re.compile(r'ALTER TABLE ONLY public\.(\w+)\s+ADD CONSTRAINT (\w+) (UNIQUE|PRIMARY KEY)( NULLS NOT DISTINCT)?\s*\(([^)]+)\)([^;]*);')
def get(path):
 return [(m[1],m[2],m[3],bool(m[4]),tuple(m[5].split(', ')),m[6].strip()) for m in p.finditer(path.read_text())]
a,b=get(root/'old-schema.sql'),get(root/'new-schema.sql')
key=lambda r:(r[0],r[2],r[3],r[4],r[5])
newkeys={key(r) for r in b}; removed=[r for r in a if key(r) not in newkeys]; rows=[]
for old in removed:
 matches=[r for r in b if old[0]==r[0] and set(r[4])<=set(old[4])]
 match=sorted(matches,key=lambda r:(len(r[4]),r[1]))[0] if matches else None
 rows.append([old[0],old[1],','.join(old[4]),old[3],old[5],match[1] if match else '',','.join(match[4]) if match else '',match[3] if match else '',match[5] if match else ''])
with (root/'schema-unique-subsets.tsv').open('w',newline='') as f:
 w=csv.writer(f,delimiter='\t');w.writerow(['table','old_constraint','old_columns','old_nulls_not_distinct','old_options','new_constraint','new_columns','new_nulls_not_distinct','new_options']);w.writerows(rows)
print('removed:',len(rows),'subset:',sum(bool(r[5]) for r in rows),'non-default old or selected new options:',[r for r in rows if r[3] or r[4] or r[7] or r[8]])
