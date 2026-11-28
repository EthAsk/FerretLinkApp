# SNI proxy in front of the server

The public address is an nginx `stream` proxy that reads the TLS server name
and passes the connection through unopened, with `proxy_protocol on` so the
server sees the visitor's address. Add to its `map $ssl_preread_server_name`:

```nginx
    support.example.com     $fl_console;
```

and, in the same `stream` context, the geofence for the console:

```nginx
geo $fl_geoblocked {
    default 0;
    include /etc/nginx/stream.d/ferretlink-geoblock.geo;
}
map $fl_geoblocked $fl_console {
    1       127.0.0.1:9;      # nothing listens: the connection is refused
    default SERVER:8444;
}
```

`ferretlink-geo-update` builds `ferretlink-geoblock.geo` from ipdeny.com
(`FERRETLINK_GEO_BLOCK`, default `ru by cn hk kp ir`) and reloads nginx. Run
it once by hand, then monthly from cron.
