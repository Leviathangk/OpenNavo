// OpenNavo-owned native boundary. Only this translation unit uses XPC audit tokens / SMAppService.
#import <Foundation/Foundation.h>
#import <AppKit/AppKit.h>
#import <ServiceManagement/ServiceManagement.h>
#import <ServiceManagement/SMErrors.h>
#import <Security/Security.h>
#import <xpc/xpc.h>
#import <bsm/libbsm.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#import <IOKit/IOMessage.h>
#import <os/log.h>
#import <errno.h>
#import <stdlib.h>
#import "../../native/firewall/FWIdentity.h"
extern void xpc_connection_get_audit_token(xpc_connection_t, audit_token_t *);
extern void xpc_dictionary_get_audit_token(xpc_object_t, audit_token_t *);
static const char *SERVICE="org.opennavo.desktop.FanHelper";
// Distinct negative codes for domain-aware SMAppService outcomes so POSIX errnos
// (e.g. ENOENT=2, ESRCH=3) are never confused with kSMError* values (e.g. kSMErrorInvalidSignature=3).
static const int SERVICE_ERR_UNKNOWN=-1;
static const int SERVICE_ERR_INVALID_SIGNATURE=-2;
static const int SERVICE_ERR_NOT_FOUND=-3;
static const int SERVICE_ERR_TIMEOUT=-4;
static SMAppService *service(void) {return [SMAppService daemonServiceWithPlistName:@"org.opennavo.desktop.FanHelper.plist"];}
int on_service_status(void) {@autoreleasepool {return (int)service().status;}}
static BOOL isSMDomain(NSError *error) {
    if (!error) return NO;
    if ([error.domain isEqualToString:NSOSStatusErrorDomain]) return YES;
    if (@available(macOS 15.0, *)) {
        if ([error.domain isEqualToString:SMAppServiceErrorDomain]) return YES;
    }
    return [error.domain isEqualToString:@"SMAppServiceErrorDomain"];
}
static BOOL containsCaseInsensitive(NSError *error, NSString *reason, NSString *needle) {
    if (!needle.length) return NO;
    NSString *desc=error.localizedDescription ?: @"";
    return [reason localizedCaseInsensitiveContainsString:needle]
        || [desc localizedCaseInsensitiveContainsString:needle];
}
static BOOL isESRCHError(NSError *error, NSString *reason) {
    if (containsCaseInsensitive(error, reason, @"no such process")) return YES;
    NSString *posixReason=[NSError errorWithDomain:NSPOSIXErrorDomain code:ESRCH userInfo:nil].localizedFailureReason;
    return containsCaseInsensitive(error, reason, posixReason);
}
static int classifyServiceError(NSError *error, BOOL unregister) {
    if (!error) return SERVICE_ERR_UNKNOWN;
    NSString *reason=error.userInfo[NSLocalizedFailureReasonErrorKey] ?: error.localizedDescription ?: @"";
    os_log(OS_LOG_DEFAULT,"OpenNavo fan helper %{public}s failed: domain=%{public}@ code=%ld (%{public}@)",
        unregister ? "unregister" : "register", error.domain, (long)error.code, reason);
    // SMAppServiceErrorDomain (and NSOSStatusErrorDomain on macOS 13–14) mixes kSMError* codes
    // (kSMErrorInvalidSignature=3) with POSIX errnos (ESRCH=3 "No such process", EINVAL=22).
    if (isSMDomain(error) && error.code==kSMErrorInvalidSignature) {
        if (unregister) {
            // Only classify as invalid signature when the reason mentions signing; otherwise
            // return the raw code so on_service_change gates NOT_FOUND on svc.status.
            if (containsCaseInsensitive(error, reason, @"sign")) {
                return SERVICE_ERR_INVALID_SIGNATURE;
            }
        } else if (!isESRCHError(error, reason)) {
            return SERVICE_ERR_INVALID_SIGNATURE;
        }
    }
    int code=(int)error.code;
    return code>0 ? code : SERVICE_ERR_UNKNOWN;
}
// 0 on success, negative SERVICE_ERR_* for classified outcomes, or the positive OS/SM error code.
// Unregister uses the completion-handler API so launchd finishes killing and reaping the daemon before returning.
int on_service_change(int install) {
    @autoreleasepool {
        SMAppService *svc=service();
        if (install) {
            NSError *error=nil;
            if ([svc registerAndReturnError:&error]) return 0;
            return classifyServiceError(error, NO);
        }
        dispatch_semaphore_t done=dispatch_semaphore_create(0);
        __block NSError *error=nil;
        [svc unregisterWithCompletionHandler:^(NSError * _Nullable result) {
            error=result;
            dispatch_semaphore_signal(done);
        }];
        // Older installed plists have no ExitTimeOut override (macOS default ~20 s); wait past it.
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 22*NSEC_PER_SEC))!=0) {
            os_log(OS_LOG_DEFAULT,"OpenNavo fan helper unregister timed out waiting for launchd");
            return SERVICE_ERR_TIMEOUT;
        }
        if (!error) return 0;
        int classified=classifyServiceError(error, YES);
        if (classified!=SERVICE_ERR_INVALID_SIGNATURE
            && (svc.status==SMAppServiceStatusNotRegistered || svc.status==SMAppServiceStatusNotFound)) {
            return SERVICE_ERR_NOT_FOUND;
        }
        return classified;
    }
}
void on_service_approval(void) {[SMAppService openSystemSettingsLoginItems];}
int on_thermal_serious(void) {return NSProcessInfo.processInfo.thermalState >= NSProcessInfoThermalStateSerious;}
// Get our actual signing team, never a user-supplied PID, pathname or Team ID. The running
// image's team is fixed until exec: FWOwnTeam reads it once instead of re-validating our own
// signature twice per heartbeat exchange (and per message in the helper). Peers are still
// verified from their audit token every time.
static NSString *ownTeam(void) {return FWOwnTeam();}
// Only a developer-signed OpenNavo.app carries a daemon it can register; `tauri dev` runs a bare, ad-hoc binary.
int on_helper_bundled(void) {
    @autoreleasepool {
        NSString *app=NSBundle.mainBundle.bundlePath;
        if (![app.pathExtension isEqualToString:@"app"] || !ownTeam().length) return 0;
        NSFileManager *files=NSFileManager.defaultManager;
        return [files fileExistsAtPath:[app stringByAppendingPathComponent:@"Contents/Library/LaunchDaemons/org.opennavo.desktop.FanHelper.plist"]]
            && [files isExecutableFileAtPath:[app stringByAppendingPathComponent:@"Contents/Library/Helpers/opennavo-fan-helper"]];
    }
}
// The root daemon has no log file; its messages go to the unified log (`log show --process opennavo-fan-helper`).
void on_helper_log(const char *message) {os_log(OS_LOG_DEFAULT,"%{public}s",message);}
static BOOL authorize(audit_token_t token, NSString *identifier) {
    NSString *team=ownTeam(); if (!team.length) return NO; // Ad-hoc signatures never enable production IPC.
    NSData *data=[NSData dataWithBytes:&token length:sizeof(token)];
    NSDictionary *attributes=@{(__bridge NSString *)kSecGuestAttributeAudit:data};
    SecCodeRef code=NULL; SecRequirementRef requirement=NULL;
    OSStatus guestStatus=SecCodeCopyGuestWithAttributes(NULL,(__bridge CFDictionaryRef)attributes,kSecCSDefaultFlags,&code);
    if (guestStatus!=errSecSuccess) {
        os_log(OS_LOG_DEFAULT,"OpenNavo fan helper peer lookup failed for %{public}@ (pid=%d, status=%d)",
            identifier, (int)audit_token_to_pid(token), (int)guestStatus);
        return NO;
    }
    NSString *rule=[NSString stringWithFormat:@"anchor apple generic and identifier \"%@\" and certificate leaf[subject.OU] = \"%@\"",identifier,team];
    OSStatus result=SecRequirementCreateWithString((__bridge CFStringRef)rule,kSecCSDefaultFlags,&requirement);
    if (result==errSecSuccess) result=SecCodeCheckValidity(code,kSecCSStrictValidate,requirement);
    if (result!=errSecSuccess) {
        os_log(OS_LOG_DEFAULT,"OpenNavo fan helper signature check failed for %{public}@ (pid=%d, status=%d)",
            identifier, (int)audit_token_to_pid(token), (int)result);
    }
    if (requirement) CFRelease(requirement); CFRelease(code);return result==errSecSuccess;
}
char *on_xpc_exchange(const char *json) {
    @autoreleasepool {
        if (!json || strlen(json)>65536 || !ownTeam().length) return NULL;
        xpc_connection_t connection=xpc_connection_create_mach_service(SERVICE,NULL,XPC_CONNECTION_MACH_SERVICE_PRIVILEGED);
        if (!connection) return NULL;
        xpc_connection_set_event_handler(connection,^(xpc_object_t event){(void)event;}); xpc_connection_resume(connection);
        xpc_object_t message=xpc_dictionary_create(NULL,NULL,0);xpc_dictionary_set_string(message,"request",json);
        dispatch_semaphore_t done=dispatch_semaphore_create(0);
        __block NSString *output=nil;
        xpc_connection_send_message_with_reply(connection,message,dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0),^(xpc_object_t reply){
            if (xpc_get_type(reply)==XPC_TYPE_DICTIONARY) {
                audit_token_t token; xpc_dictionary_get_audit_token(reply,&token);
                const char *text=xpc_dictionary_get_string(reply,"response");
                if (text && strlen(text)<=65536 && authorize(token,@"org.opennavo.desktop.FanHelper")) output=[NSString stringWithUTF8String:text];
            } else if (xpc_get_type(reply)==XPC_TYPE_ERROR) {
                const char *desc=xpc_dictionary_get_string(reply,XPC_ERROR_KEY_DESCRIPTION);
                os_log(OS_LOG_DEFAULT,"OpenNavo fan helper XPC error: %{public}s",desc ?: "unknown");
            }
            dispatch_semaphore_signal(done);
        });
        long result=dispatch_semaphore_wait(done,dispatch_time(DISPATCH_TIME_NOW,8*NSEC_PER_SEC));
        // Cancellation can race the reply. The block owns its captured state until it completes.
        xpc_connection_cancel(connection);
        if (result!=0) os_log(OS_LOG_DEFAULT,"OpenNavo fan helper XPC request timed out");
        return result==0 && output ? strdup(output.UTF8String) : NULL;
    }
}
void on_bridge_free(char *value) {free(value);}
typedef char *(*handler_t)(const char *,int);
static handler_t handler;
static void (^receive)(xpc_object_t);
// Each peer and each message is authorized from its audit token; no arbitrary SMC/file/process API.
void on_xpc_serve(handler_t callback) {
    handler=callback;
    xpc_connection_t listener=xpc_connection_create_mach_service(SERVICE,dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0),XPC_CONNECTION_MACH_SERVICE_LISTENER);
    xpc_connection_set_event_handler(listener,^(xpc_object_t object){
        if (xpc_get_type(object)!=XPC_TYPE_CONNECTION) return;
        xpc_connection_t peer=(xpc_connection_t)object;
        audit_token_t token;xpc_connection_get_audit_token(peer,&token);
        if (!authorize(token,@"com.opennavo.desktop")) {xpc_connection_cancel(peer);return;}
        xpc_connection_set_event_handler(peer,^(xpc_object_t message){
            if (xpc_get_type(message)==XPC_TYPE_ERROR) {xpc_connection_cancel(peer);xpc_connection_set_event_handler(peer,^(xpc_object_t ignored){(void)ignored;});return;}
            if (xpc_get_type(message)!=XPC_TYPE_DICTIONARY) return;
            audit_token_t audit;xpc_dictionary_get_audit_token(message,&audit);
            const char *request=xpc_dictionary_get_string(message,"request");
            if (!request || strlen(request)>65536) return;
            BOOL allowed=authorize(audit,@"com.opennavo.desktop");
            char *response=handler(request,allowed);
            xpc_object_t reply=xpc_dictionary_create_reply(message);
            if (reply && response) {xpc_dictionary_set_string(reply,"response",response);xpc_connection_send_message(peer,reply);}
            if (response) free(response);
        });xpc_connection_resume(peer);
    });xpc_connection_resume(listener);
    // Retain the listener for daemon lifetime.
    receive=^(xpc_object_t unused){(void)unused;(void)listener;};
}
static io_connect_t powerPort;
static IONotificationPortRef powerNotifications;
static io_object_t powerNotifier;
static void (*powerCallback)(void);
static void powerMessage(void *context,io_service_t service,uint32_t type,void *argument) {
    (void)context;(void)service;
    if (type==kIOMessageSystemWillSleep || type==kIOMessageSystemWillPowerOff) powerCallback();
    if (type==kIOMessageSystemWillSleep || type==kIOMessageCanSystemSleep) IOAllowPowerChange(powerPort,(long)argument);
}
int on_helper_sleep_observer(void (*callback)(void)) {
    powerCallback=callback;
    // Kernel power notifications reach a root launch daemon without a GUI login session.
    powerPort=IORegisterForSystemPower(NULL,&powerNotifications,powerMessage,&powerNotifier);
    if (!powerPort || !powerNotifications) return -1;
    CFRunLoopSourceRef source=IONotificationPortGetRunLoopSource(powerNotifications);
    if (!source) return -1;
    CFRunLoopAddSource(CFRunLoopGetCurrent(),source,kCFRunLoopCommonModes);
    return 0;
}
void on_run_loop(void) {@autoreleasepool {[NSRunLoop.mainRunLoop run];}}
int on_helper_identity(void) {
    @autoreleasepool {
        NSString *team=ownTeam(); if (!team.length) return 0;
        SecCodeRef code=NULL; SecRequirementRef requirement=NULL;
        NSString *rule=[NSString stringWithFormat:@"anchor apple generic and identifier \"org.opennavo.desktop.FanHelper\" and certificate leaf[subject.OU] = \"%@\"",team];
        OSStatus selfStatus=SecCodeCopySelf(kSecCSDefaultFlags,&code);
        if (selfStatus!=errSecSuccess) {
            os_log(OS_LOG_DEFAULT,"OpenNavo fan helper self lookup failed (status=%d)",(int)selfStatus);
            return 0;
        }
        OSStatus result=SecRequirementCreateWithString((__bridge CFStringRef)rule,kSecCSDefaultFlags,&requirement);
        if (result==errSecSuccess) result=SecCodeCheckValidity(code,kSecCSStrictValidate,requirement);
        if (result!=errSecSuccess) {
            os_log(OS_LOG_DEFAULT,"OpenNavo fan helper self signature check failed (status=%d)",(int)result);
        }
        if (requirement) CFRelease(requirement); CFRelease(code); return result==errSecSuccess;
    }
}
