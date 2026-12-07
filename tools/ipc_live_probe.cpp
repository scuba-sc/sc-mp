// SPDX-License-Identifier: GPL-3.0-only
// Load the real multiplayer module with synthetic SDK services, then prove its
// same-PC UDP handshake against a real rules process. No game or native game
// services are used. Do not send a separate HELLO as a port-readiness check.
//
// Run the CMake target ipc-live-probe with <multiplayer-module> <rules-port>.
#include <sco_api.h>
#include <sco_net.h>
#include <sco_storage.h>
#include <sc_private_session.h>
#include <charconv>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <thread>
#if defined(_WIN32)
#  include <windows.h>
#else
#  include <dlfcn.h>
#endif

namespace {
sco_command_fn connectRules=nullptr;
sco_event_fn tick=nullptr;
void* tickContext=nullptr;
unsigned channels=0;
bool acknowledged=false,waiting=false;

sco_result Register(sco_plugin*,const sco_command* cmd) {
    if(!std::strcmp(cmd->name,"multiplayer.rules.connect")) connectRules=cmd->fn;
    return SCO_OK;
}
sco_result Subscribe(sco_plugin*,const char* event,sco_event_fn fn,void* ctx) {
    if(!std::strcmp(event,"tick")) { tick=fn;tickContext=ctx; }
    return SCO_OK;
}
sco_result Unsubscribe(sco_plugin*,const char* event,sco_event_fn) {
    if(!std::strcmp(event,"tick")) { tick=nullptr;tickContext=nullptr; }
    return SCO_OK;
}
void Log(sco_plugin*,sco_log_level level,const char* message) {
    std::printf("[plugin] %s\n",message);
    if(waiting && level==SCO_LOG_INFO && !std::strcmp(message,"rules IPC handshake complete")) acknowledged=true;
}
sco_result Peers(sco_net_peer* out,uint32_t* count) {
    const uint32_t capacity=*count;*count=1;
    if(!capacity) return SCO_TOO_MANY;
    out[0]={1,0};return SCO_OK;
}
sco_result Get(sco_plugin*,const char* key,void* out,uint32_t* count) {
    if(std::strcmp(key,"name")) { *count=0;return SCO_NOT_FOUND; }
    constexpr char name[]="ProbePilot";
    const uint32_t capacity=*count;*count=sizeof(name)-1;
    if(capacity<*count) return SCO_TOO_MANY;
    std::memcpy(out,name,*count);return SCO_OK;
}
sco_net_v1 net{};
sco_storage_v1 storage{};
sc_private_session_v1 broker{};
sco_result Query(const char* name,uint32_t version,const void** out) {
    *out=nullptr;
    if(!std::strcmp(name,SCO_NET_NAME) && version==SCO_NET_VERSION_1_0) *out=&net;
    else if(!std::strcmp(name,SCO_STORAGE_NAME) && version==SCO_STORAGE_VERSION_1_1) *out=&storage;
    else if(!std::strcmp(name,SC_PRIVATE_SESSION_NAME) && version==SC_PRIVATE_SESSION_VERSION) *out=&broker;
    return *out?SCO_OK:SCO_NOT_FOUND;
}

int ObserveAck(int port) {
    if(!connectRules || !tick || channels!=7) {
        std::fprintf(stderr,"missing rules.connect, tick subscription or required channels (%u registered)\n",channels);
        return 2;
    }
    sco_arg arg{};arg.type=SCO_ARG_INT;arg.v.i=port;
    char out[512]{};
    const auto result=connectRules(&arg,1,nullptr,out,sizeof(out));
    std::printf("rules.connect -> %d: %s\n",static_cast<int>(result),out);
    if(result!=SCO_OK) return 1;

    using namespace std::chrono;
    const auto deadline=steady_clock::now()+seconds(4);
    waiting=true;
    do {
        tick("tick",nullptr,tickContext);
        if(acknowledged) return 0;
        std::this_thread::sleep_for(milliseconds(20));
    } while(steady_clock::now()<deadline);
    std::fputs("no rules IPC handshake confirmation received\n",stderr);
    return 1;
}
}

int main(int argc,char** argv) {
    int port=0;
    if(argc!=3) { std::fputs("usage: ipc_live_probe <multiplayer-module> <port>\n",stderr);return 2; }
    const char* end=argv[2]+std::strlen(argv[2]);
    const auto parsed=std::from_chars(argv[2],end,port);
    if(parsed.ec!=std::errc{} || parsed.ptr!=end || port<1 || port>65535) {
        std::fputs("rules port must be an integer from 1 to 65535\n",stderr);return 2;
    }
#if defined(_WIN32)
    HMODULE module=LoadLibraryA(argv[1]);
    if(!module) { std::fprintf(stderr,"LoadLibrary failed (%lu)\n",GetLastError());return 2; }
    auto symbol=[&](const char* name) { return GetProcAddress(module,name); };
    auto closeModule=[&] { FreeLibrary(module); };
#else
    void* module=dlopen(argv[1],RTLD_NOW);
    if(!module) { std::fprintf(stderr,"dlopen failed: %s\n",dlerror());return 2; }
    auto symbol=[&](const char* name) { return dlsym(module,name); };
    auto closeModule=[&] { dlclose(module); };
#endif
    const auto load=reinterpret_cast<sco_plugin_load_fn>(symbol("sco_plugin_load"));
    const auto unload=reinterpret_cast<sco_plugin_unload_fn>(symbol("sco_plugin_unload"));
    if(!load || !unload) {
        std::fputs("missing sco_plugin_load or sco_plugin_unload\n",stderr);
        closeModule();return 2;
    }

    net.size=sizeof(net);net.is_active=[] { return 1; };net.get_peers=Peers;net.self_peer=[] { return uint64_t{1}; };
    net.send_channel=[](sco_plugin*,const char*,const void*,uint32_t) { return SCO_OK; };
    net.register_channel=[](sco_plugin*,const char*,uint32_t,uint32_t,sco_net_on_message,void*) { ++channels;return SCO_OK; };
    net.unregister_channel=[](sco_plugin*,const char*) { return SCO_OK; };
    storage.size=sizeof(storage);storage.get=Get;
    broker.size=sizeof(broker);
    broker.get_state=[](sc_private_session_state_v1* out) { out->state=SC_PRIVATE_SESSION_HOSTING;out->peer_count=1;return SCO_OK; };

    sco_api api{};api.size=sizeof(api);api.major=SCO_API_MAJOR;api.minor=SCO_API_MINOR;
    api.register_command=Register;api.subscribe=Subscribe;api.unsubscribe=Unsubscribe;api.log=Log;api.query_service=Query;
    alignas(64) unsigned char plugStorage[256]{};
    auto* owner=reinterpret_cast<sco_plugin*>(plugStorage);
    std::puts("SDK services and private-session state: synthetic. Rules UDP: live loopback. No game.");
    const auto loaded=load(&api,owner);
    if(loaded!=SCO_OK) {
        std::fprintf(stderr,"sco_plugin_load failed (%d)\n",static_cast<int>(loaded));
        closeModule();return 2;
    }
    const int result=ObserveAck(port);
    waiting=false;
    unload();closeModule();
    return result;
}
