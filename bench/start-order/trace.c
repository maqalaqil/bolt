/* trace ADDRESSES OUT CMD...: which functions of CMD run until it starts another program?
 * Every function entry gets a breakpoint, which disappears on its first hit. ARM64 only.
 * Single steps are no alternative: they break the exclusive loads and stores of locks. */
#define _GNU_SOURCE
#include <elf.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ptrace.h>
#include <sys/uio.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>
#define N 60000
static unsigned long at[N], old[N]; static unsigned hit[N], n, hits;
static int cmp(const void*a,const void*b){ unsigned long x=*(unsigned long*)a,y=*(unsigned long*)b; return x<y?-1:x>y; }
static int put(pid_t p, unsigned long a, unsigned insn, unsigned *was){ unsigned long w=a&~7ul, v=ptrace(PTRACE_PEEKTEXT,p,w,0); unsigned s=(a&4)*8; if(was)*was=v>>s; v=(v&~(0xfffffffful<<s))|((unsigned long)insn<<s); return ptrace(PTRACE_POKETEXT,p,w,v); }
int main(int c, char **v){
  FILE*f=fopen(v[1],"r"); while(n<N && fscanf(f,"%lx",&at[n])==1) n++; fclose(f); qsort(at,n,sizeof *at,cmp);
  unsigned m=0; for(unsigned i=0;i<n;i++) if(!i||at[i]!=at[i-1]) at[m++]=at[i]; n=m;
  pid_t p=fork(); if(!p){ ptrace(PTRACE_TRACEME,0,0,0); execvp(v[3],v+3); _exit(127); }
  int s; waitpid(p,&s,0); if(!WIFSTOPPED(s)) return 1;
  ptrace(PTRACE_SETOPTIONS,p,0,PTRACE_O_TRACECLONE|PTRACE_O_TRACEFORK|PTRACE_O_TRACEVFORK|PTRACE_O_TRACEEXEC|PTRACE_O_EXITKILL);
  for(unsigned i=0;i<n;i++){ unsigned w; if(put(p,at[i],0xd4200000,&w)) return 2; old[i]=w; }
  ptrace(PTRACE_CONT,p,0,0);
  for(;;){ pid_t t=waitpid(-1,&s,__WALL); if(t<0) break; if(!WIFSTOPPED(s)) continue;
    int sig=WSTOPSIG(s), ev=s>>16;
    if(ev==PTRACE_EVENT_EXEC){ ptrace(PTRACE_DETACH,t,0,0); continue; }
    if(sig==SIGTRAP && !ev){ struct user_regs_struct r; struct iovec io={&r,sizeof r}; ptrace(PTRACE_GETREGSET,t,NT_PRSTATUS,&io);
      unsigned long a=r.pc, *q=bsearch(&a,at,n,sizeof *at,cmp); if(q){ unsigned i=q-at; put(t,a,old[i],0); hit[hits++]=i; sig=0; } }
    else if(sig==SIGSTOP||ev) sig=0;
    ptrace(PTRACE_CONT,t,0,sig); }
  f=fopen(v[2],"w"); for(unsigned i=0;i<hits;i++) fprintf(f,"%lx\n",at[hit[i]]); fclose(f);
  fprintf(stderr,"%u of %u functions used\n",hits,n); }
