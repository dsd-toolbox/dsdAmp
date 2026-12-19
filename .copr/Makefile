# COPR source type "SCM", method "make srpm". Nothing calls this until a COPR
# project exists (publishing is a later issue). `outdir` is COPR's output directory.
srpm:
	test -n "$(outdir)"
	dnf -y install cargo rust gcc git-core rpm-build xz gzip
	packaging/make-srpm.sh HEAD "$(outdir)"
