# U-Boot's preboot for uboot-shim: build.sh joins its lines into CONFIG_PREBOOT.
setexpr.q env *@ENV@
if test ${env} != 0; then
    setexpr.q envn *@ENV_LEN@
    env import -t ${env} ${envn}
fi
if test "${usb}" != 0; then usb start; fi
setexpr.q hook *@HOOK@
if test ${hook} != 0; then go ${hook} 1; fi
