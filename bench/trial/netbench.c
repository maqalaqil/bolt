// netbench serve PORT [ADDR] | idle ADDR PORT SECS | up|down ADDR PORT SECS STREAMS | rr|conn ADDR PORT N | udp ADDR PORT N | dns NAME N [SERVER]
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>
#define B (128<<10)
static double now(){struct timespec t;clock_gettime(CLOCK_MONOTONIC,&t);return t.tv_sec+t.tv_nsec/1e9;}
static void die(const char*s){perror(s);exit(1);}
static struct sockaddr_in at(const char*a,const char*p){struct sockaddr_in s={.sin_family=AF_INET,.sin_port=htons(atoi(p))};if(!inet_aton(a,&s.sin_addr))die("addr");return s;}
static int one=1;
static void*session(void*v){int f=(long)v;char*b=malloc(B);memset(b,7,B);setsockopt(f,6,TCP_NODELAY,&one,4);
 char m;if(read(f,&m,1)!=1)goto out;
 if(m=='U'){long t=0;ssize_t n;while((n=read(f,b,B))>0)t+=n;if(write(f,&t,8)<0){}}
 else if(m=='D'){while(send(f,b,B,MSG_NOSIGNAL)>0);}
 else if(m=='R'){ssize_t n;while((n=read(f,b,B))>0)if(send(f,b,n,MSG_NOSIGNAL)<0)break;}
out:close(f);free(b);return 0;}
static void*udpecho(void*v){int f=(long)v;char b[2048];struct sockaddr_in c;for(;;){socklen_t l=sizeof c;ssize_t n=recvfrom(f,b,sizeof b,0,(void*)&c,&l);if(n>0)sendto(f,b,n,0,(void*)&c,l);}}
static int dial(struct sockaddr_in*s){int f=socket(AF_INET,SOCK_STREAM|SOCK_CLOEXEC,0);if(connect(f,(void*)s,sizeof*s))die("connect");setsockopt(f,6,TCP_NODELAY,&one,4);return f;}
static struct sockaddr_in T;static double stop;static char mode;
static void*bulk(void*v){char*b=malloc(B);memset(b,7,B);int f=dial(&T);long t=0;if(write(f,&mode,1)!=1)die("w");
 if(mode=='U'){while(now()<stop){ssize_t n=write(f,b,B);if(n<=0)die("write");}shutdown(f,SHUT_WR);if(read(f,&t,8)!=8)die("count");}
 else{while(now()<stop){ssize_t n=read(f,b,B);if(n<=0)die("read");t+=n;}}
 close(f);return (void*)t;}
static int cmp(const void*a,const void*b){double x=*(double*)a-*(double*)b;return x<0?-1:x>0;}
static void show(const char*w,double*v,int n){qsort(v,n,8,cmp);printf("%s %.2f %.2f %.2f %.2f\n",w,v[n/2]*1e6,v[n*95/100]*1e6,v[n*99/100]*1e6,v[n-1]*1e6);}
int main(int c,char**v){signal(SIGPIPE,SIG_IGN);if(c<3)return 2;
 if(!strcmp(v[1],"serve")){struct sockaddr_in s=at(c>3?v[3]:"0.0.0.0",v[2]);pthread_t t;int u=socket(AF_INET,SOCK_DGRAM,0);if(bind(u,(void*)&s,sizeof s))die("udp");pthread_create(&t,0,udpecho,(void*)(long)u);
  int l=socket(AF_INET,SOCK_STREAM,0);setsockopt(l,1,SO_REUSEADDR,&one,4);if(bind(l,(void*)&s,sizeof s)||listen(l,1024))die("bind");puts("ready");fflush(stdout);
  for(;;){int f=accept(l,0,0);if(f<0)continue;pthread_create(&t,0,session,(void*)(long)f);pthread_detach(t);}}
 if(!strcmp(v[1],"up")||!strcmp(v[1],"down")){T=at(v[2],v[3]);mode=v[1][0]=='u'?'U':'D';double s=atof(v[4]);int n=atoi(v[5]);pthread_t t[64];double a=now();stop=a+s;for(int i=0;i<n;i++)pthread_create(t+i,0,bulk,0);long sum=0;for(int i=0;i<n;i++){void*r;pthread_join(t[i],&r);sum+=(long)r;}printf("gbit %.2f\n",sum*8/1e9/(now()-a));return 0;}
 if(!strcmp(v[1],"rr")){T=at(v[2],v[3]);int n=atoi(v[4]);double*d=malloc(n*8);char b[64]={0};int f=dial(&T);if(write(f,"R",1)!=1)die("w");for(int i=-200;i<n;i++){double a=now();if(write(f,b,64)!=64||recv(f,b,64,MSG_WAITALL)!=64)die("rr");if(i>=0)d[i]=now()-a;}show("us",d,n);return 0;}
 if(!strcmp(v[1],"conn")){T=at(v[2],v[3]);int n=atoi(v[4]);double*d=malloc(n*8);char b[2]="R";for(int i=-20;i<n;i++){double a=now();int f=dial(&T);if(write(f,"Rx",2)!=2||recv(f,b,1,0)!=1)die("conn");close(f);if(i>=0)d[i]=now()-a;}show("us",d,n);return 0;}
 if(!strcmp(v[1],"idle")){T=at(v[2],v[3]);char b[2]="R";int f=dial(&T);if(write(f,"Rx",2)!=2||recv(f,b,1,0)!=1)die("idle");sleep(atoi(v[4]));return 0;}
 if(!strcmp(v[1],"udp")){T=at(v[2],v[3]);int n=atoi(v[4]),lost=0;double*d=malloc(n*8);char b[64]={0};int f=socket(AF_INET,SOCK_DGRAM,0);struct timeval w={1,0};setsockopt(f,1,SO_RCVTIMEO,&w,sizeof w);connect(f,(void*)&T,sizeof T);for(int i=-200;i<n;i++){double a=now();send(f,b,64,0);if(recv(f,b,64,0)!=64)lost++;if(i>=0)d[i]=now()-a;}show("us",d,n);if(lost)printf("lost %d\n",lost);return 0;}
 if(!strcmp(v[1],"dns")){char srv[64]="";if(c>4)strcpy(srv,v[4]);else{FILE*r=fopen("/etc/resolv.conf","r");char l[256];while(r&&fgets(l,256,r))if(sscanf(l,"nameserver %63s",srv)==1)break;}
  T=at(srv,"53");int n=atoi(v[3]);double*d=malloc(n*8);unsigned char q[300]={0,0,1,0,0,1};int p=12;for(char*s=strdup(v[2]),*w;(w=strsep(&s,"."));){q[p++]=strlen(w);memcpy(q+p,w,strlen(w));p+=strlen(w);}q[p++]=0;q[p++]=0;q[p++]=1;q[p++]=0;q[p++]=1;int bad=0;
  for(int i=-20;i<n;i++){unsigned char b[600];q[0]=i>>8;q[1]=i;double a=now();int f=socket(AF_INET,SOCK_DGRAM,0);struct timeval w={3,0};setsockopt(f,1,SO_RCVTIMEO,&w,sizeof w);connect(f,(void*)&T,sizeof T);send(f,q,p,0);ssize_t m=recv(f,b,600,0);close(f);if(m<p||b[7]==0)bad++;if(i>=0)d[i]=now()-a;}show("us",d,n);if(bad)printf("bad %d\n",bad);return 0;}
 return 2;}
