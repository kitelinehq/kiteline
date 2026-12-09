#!/bin/sh
# Package pre-remove script (nfpm: deb prerm, rpm %preun). On a real removal (not an upgrade), say that the
# background service, if set up with `kl install`, runs its own copy of kl and is not removed with the package.
# deb: $1 = remove (removal) or upgrade/failed-upgrade.  rpm: $1 = versions left afterwards (0 = removal).
case "${1:-}" in
  remove | 0)
    echo "Removing kiteline. If you set up the background service with \`kl install\`, it keeps running its own copy: run \`kl uninstall\` (as yourself) to remove it, before or after removing the package."
    ;;
esac
exit 0
