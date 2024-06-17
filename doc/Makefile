MANPATH = $(PWD)/man

all: 	$(MANPATH)/man1/expectb.1.gz
	MANPATH=$(MANPATH) man expectb

$(MANPATH)/man1/expectb.1.gz: expectb.1
	mkdir -p $(@D) && gzip <$^ >$@
	
clean:
	rm -rf $(MANPATH)/man1
