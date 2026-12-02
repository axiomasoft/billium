import subprocess, re
refs=['4672f909530eeafea656f40dc4a3184c04bd7b7a','4eec4883148da97310d3c8186dc9558a10386b9a']
result={}
for ref in refs:
    paths=subprocess.check_output(['git','ls-tree','-r','--name-only',ref,'packages/core/database/migrations'],text=True).splitlines()
    contents=[(p,subprocess.check_output(['git','show',f'{ref}:{p}'],text=True)) for p in paths if p.endswith('.php')]
    text='\n'.join(s for _,s in contents)
    objects={}
    for kind in ['TABLE','FUNCTION','INDEX','TRIGGER']:
        pat=r'(?im)\bCREATE\s+(?:OR\s+REPLACE\s+)?(?:UNIQUE\s+)?'+kind+r'\s+(?:IF\s+NOT\s+EXISTS\s+)?([\w.]+)'
        objects[kind]={v.lower() for v in re.findall(pat,text)}
    functions={}
    for path,s in contents:
        for m in re.finditer(r'(?is)\bCREATE\s+(?:OR\s+REPLACE\s+)?FUNCTION\s+([\w.]+)\s*\(.*?\).*?\bAS\s+\$\$(.*?)\$\$',s):
            functions[m.group(1).lower()]=(re.sub(r'\s+',' ',m.group(2).strip()),path)
    constraints={x.lower() for x in re.findall(r'(?i)\b(?:ADD\s+)?CONSTRAINT\s+(\w+)',text)}
    drops={x.lower() for x in re.findall(r'(?i)\bDROP\s+CONSTRAINT\s+(?:IF\s+EXISTS\s+)?(\w+)',text)}
    result[ref]=(objects,functions,constraints,drops)
    print(ref,'files',len(contents),'functions extracted',len(functions))
a,b=result.values()
for kind in a[0]:
    x,y=a[0][kind],b[0][kind]
    print(kind,'counts',len(x),len(y),'local-only',sorted(x-y),'remote-only',sorted(y-x))
print('changed function bodies:',sorted(x for x in a[1].keys() & b[1].keys() if a[1][x][0]!=b[1][x][0]))
print('local-only constraint identifiers:',sorted(a[2]-b[2]))
print('local dropped constraint identifiers:',sorted(a[3]))
