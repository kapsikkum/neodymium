{ self }:
{ config, lib, pkgs, ... }:
let
  cfg = config.services.neodymium;
  inherit (lib) mkEnableOption mkOption mkIf types;
  formattedBindAddress =
    if lib.hasInfix ":" cfg.bindAddress && !lib.hasPrefix "[" cfg.bindAddress
    then "[${cfg.bindAddress}]"
    else cfg.bindAddress;
in
{
  options.services.neodymium = {
    enable = mkEnableOption "Neodymium BitTorrent DHT crawler and meta-search indexer";

    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "neodymium.packages.${pkgs.stdenv.hostPlatform.system}.default";
      description = "Neodymium package to run.";
    };

    user = mkOption {
      type = types.str;
      default = "neodymium";
      description = "System user for the Neodymium service. Must exist when using a custom name.";
    };

    group = mkOption {
      type = types.str;
      default = "neodymium";
      description = "System group for the Neodymium service. Must exist when using a custom name.";
    };

    dataDir = mkOption {
      type = types.str;
      default = "/var/lib/neodymium";
      description = "Directory for the Neodymium database, search index, and site definitions.";
    };

    bindAddress = mkOption {
      type = types.str;
      default = "127.0.0.1";
      description = "IP address the HTTP server listens on. Defaults to 127.0.0.1 so first-boot /setup is not exposed; set to \"0.0.0.0\" or place behind a reverse proxy after setup/env bootstrap.";
    };

    port = mkOption {
      type = types.port;
      default = 4000;
      description = "TCP port for the Neodymium web UI and APIs.";
    };

    dhtBindAddress = mkOption {
      type = types.str;
      default = "0.0.0.0";
      description = "IP address for the DHT UDP socket.";
    };

    dhtPort = mkOption {
      type = types.port;
      default = 0;
      description = "UDP port for the DHT crawler (0 selects an ephemeral port).";
    };

    openFirewall = mkOption {
      type = types.bool;
      default = false;
      description = "Open the Neodymium HTTP and configured DHT UDP ports in the firewall.";
    };

    environmentFile = mkOption {
      type = types.nullOr types.path;
      default = null;
      example = "/run/secrets/neodymium.env";
      description = "Optional environment file loaded by systemd. Useful for initial admin credentials and secrets.";
    };

    environment = mkOption {
      type = types.attrsOf types.str;
      default = { };
      example = {
        RUST_LOG = "neodymium=debug";
        NEODYMIUM_ADMIN_USER = "admin";
      };
      description = "Extra environment variables for the Neodymium service.";
    };
  };

  config = mkIf cfg.enable {
    users.users.${cfg.user} = mkIf (cfg.user == "neodymium") {
      isSystemUser = true;
      group = cfg.group;
      home = cfg.dataDir;
      description = "Neodymium service user";
    };
    users.groups.${cfg.group} = mkIf (cfg.group == "neodymium") { };

    systemd.tmpfiles.rules = [
      "d '${cfg.dataDir}' 0750 ${cfg.user} ${cfg.group} -"
    ];

    systemd.services.neodymium = {
      description = "Neodymium BitTorrent indexer";
      documentation = [ "https://github.com/kapsikkum/neodymium" ];
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      environment = {
        NEODYMIUM_DATA_DIR = cfg.dataDir;
        BIND_ADDR = "${formattedBindAddress}:${toString cfg.port}";
        DHT_BIND_IP = cfg.dhtBindAddress;
        DHT_PORT = toString cfg.dhtPort;
      } // cfg.environment;
      serviceConfig = {
        ExecStart = "${lib.getExe cfg.package} serve";
        User = cfg.user;
        Group = cfg.group;
        WorkingDirectory = cfg.dataDir;
        EnvironmentFile = mkIf (cfg.environmentFile != null) cfg.environmentFile;
        Restart = "on-failure";
        RestartSec = 5;
        TimeoutStopSec = 30;
        LimitNOFILE = 65536;
        UMask = "0027";
        NoNewPrivileges = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        ReadWritePaths = [ cfg.dataDir ];
        RestrictAddressFamilies = [ "AF_INET" "AF_INET6" "AF_UNIX" ];
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
      };
    };

    networking.firewall.allowedTCPPorts = mkIf cfg.openFirewall [ cfg.port ];
    networking.firewall.allowedUDPPorts = mkIf (cfg.openFirewall && cfg.dhtPort != 0) [ cfg.dhtPort ];
  };
}
