#!/bin/sh
# Package post-install script (nfpm: deb postinst, rpm %post). On an upgrade, remind the user that the
# background service (`kl install`, a systemd --user unit running its own copy of kl) keeps the old version
# until `kl install` runs again: this script runs as root and cannot restart another user's service.
# deb: $1 = configure, $2 = the previously configured version (empty on a first install).
# rpm: $1 = how many versions are installed after this transaction (2 or more on an upgrade).
upgrade=
case "${1:-}" in
  configure) [ -n "${2:-}" ] && upgrade=1 ;;
  [2-9]) upgrade=1 ;;
esac
if [ -n "$upgrade" ]; then
  echo "kiteline upgraded. If you use the background service, run \`kl install\` again (as yourself, not root) to restart it on this version; \`kl doctor\` shows a mismatch."
fi
exit 0
