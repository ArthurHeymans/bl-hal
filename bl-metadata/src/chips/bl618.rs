use crate::*;
pub const METADATA: Metadata = Metadata {
    name: "BL618",
    family: "bl616",
    core: Core {
        name: "e907",
        arch: "riscv32",
        xtal_hz: 40000000,
        pins: &[
            0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21,
            22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34,
        ],
        uart_mux_count: 12,
    },
    memory: &[
        MemoryRegion {
            name: "OCRAM",
            kind: MemoryKind::Ram,
            address: 0x62fc0400,
            size: 0x4fc00,
        },
        MemoryRegion {
            name: "WRAM",
            kind: MemoryKind::Ram,
            address: 0x63010000,
            size: 0x28000,
        },
        MemoryRegion {
            name: "XIP_FLASH",
            kind: MemoryKind::Flash,
            address: 0xa0000000,
            size: 0x400000,
        },
    ],
    interrupts: &[
        Interrupt {
            name: "MSOFT",
            number: 3,
        },
        Interrupt {
            name: "MTIME",
            number: 7,
        },
        Interrupt {
            name: "MEXT",
            number: 11,
        },
        Interrupt {
            name: "CLIC_SOFT_PEND",
            number: 12,
        },
        Interrupt {
            name: "BMX_MCU_BUS_ERR",
            number: 16,
        },
        Interrupt {
            name: "BMX_MCU_TO",
            number: 17,
        },
        Interrupt {
            name: "DBI",
            number: 18,
        },
        Interrupt {
            name: "SDU_SOFT_RST",
            number: 19,
        },
        Interrupt {
            name: "AUDIO",
            number: 20,
        },
        Interrupt {
            name: "RF_TOP_INT0",
            number: 21,
        },
        Interrupt {
            name: "RF_TOP_INT1",
            number: 22,
        },
        Interrupt {
            name: "SDIO",
            number: 23,
        },
        Interrupt {
            name: "WIFI_TBTT_SLEEP",
            number: 24,
        },
        Interrupt {
            name: "SEC_ENG_ID1",
            number: 25,
        },
        Interrupt {
            name: "SEC_ENG_ID0",
            number: 26,
        },
        Interrupt {
            name: "SEC_ENG_ID1_CDET",
            number: 27,
        },
        Interrupt {
            name: "SEC_ENG_ID0_CDET",
            number: 28,
        },
        Interrupt {
            name: "SF_CTRL_ID1",
            number: 29,
        },
        Interrupt {
            name: "SF_CTRL_ID0",
            number: 30,
        },
        Interrupt {
            name: "DMA0_ALL",
            number: 31,
        },
        Interrupt {
            name: "DVP2BUS_INT0",
            number: 32,
        },
        Interrupt {
            name: "SDH",
            number: 33,
        },
        Interrupt {
            name: "DVP2BUS_INT1",
            number: 34,
        },
        Interrupt {
            name: "WIFI_TBTT_WAKEUP",
            number: 35,
        },
        Interrupt {
            name: "IRRX",
            number: 36,
        },
        Interrupt {
            name: "USB",
            number: 37,
        },
        Interrupt {
            name: "AUPDM",
            number: 38,
        },
        Interrupt {
            name: "MJPEG",
            number: 39,
        },
        Interrupt {
            name: "EMAC",
            number: 40,
        },
        Interrupt {
            name: "GPADC_DMA",
            number: 41,
        },
        Interrupt {
            name: "EFUSE",
            number: 42,
        },
        Interrupt {
            name: "SPI0",
            number: 43,
        },
        Interrupt {
            name: "UART0",
            number: 44,
        },
        Interrupt {
            name: "UART1",
            number: 45,
        },
        Interrupt {
            name: "GPIO_DMA",
            number: 47,
        },
        Interrupt {
            name: "I2C0",
            number: 48,
        },
        Interrupt {
            name: "PWM",
            number: 49,
        },
        Interrupt {
            name: "TIMER0_CH0",
            number: 52,
        },
        Interrupt {
            name: "TIMER0_CH1",
            number: 53,
        },
        Interrupt {
            name: "TIMER0_WDT",
            number: 54,
        },
        Interrupt {
            name: "I2C1",
            number: 55,
        },
        Interrupt {
            name: "I2S",
            number: 56,
        },
        Interrupt {
            name: "GPIO_INT0",
            number: 60,
        },
        Interrupt {
            name: "DM",
            number: 61,
        },
        Interrupt {
            name: "BT",
            number: 62,
        },
        Interrupt {
            name: "M154_REQ_ACK",
            number: 63,
        },
        Interrupt {
            name: "M154_INT",
            number: 64,
        },
        Interrupt {
            name: "M154_AES",
            number: 65,
        },
        Interrupt {
            name: "PDS_WAKEUP",
            number: 66,
        },
        Interrupt {
            name: "HBN_OUT0",
            number: 67,
        },
        Interrupt {
            name: "HBN_OUT1",
            number: 68,
        },
        Interrupt {
            name: "BOD",
            number: 69,
        },
        Interrupt {
            name: "WIFI",
            number: 70,
        },
        Interrupt {
            name: "BZ_PHY_INT",
            number: 71,
        },
        Interrupt {
            name: "BLE",
            number: 72,
        },
        Interrupt {
            name: "MAC_INT_TIMER",
            number: 73,
        },
        Interrupt {
            name: "MAC_INT_MISC",
            number: 74,
        },
        Interrupt {
            name: "MAC_INT_RX_TRIGGER",
            number: 75,
        },
        Interrupt {
            name: "MAC_INT_TX_TRIGGER",
            number: 76,
        },
        Interrupt {
            name: "MAC_INT_GEN",
            number: 77,
        },
        Interrupt {
            name: "MAC_INT_PROT_TRIGGER",
            number: 78,
        },
        Interrupt {
            name: "WIFI_IPC",
            number: 79,
        },
    ],
    pin_functions: &[
        PinFunction {
            peripheral: "I2C",
            signal: "SCL",
            pins: &[0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30, 32, 34],
        },
        PinFunction {
            peripheral: "I2C",
            signal: "SDA",
            pins: &[1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31, 33],
        },
        PinFunction {
            peripheral: "SPI",
            signal: "SCLK",
            pins: &[1, 5, 9, 13, 17, 21, 25, 29, 33],
        },
        PinFunction {
            peripheral: "SPI",
            signal: "MISO",
            pins: &[2, 6, 10, 14, 18, 22, 26, 30, 34],
        },
        PinFunction {
            peripheral: "SPI",
            signal: "MOSI",
            pins: &[3, 7, 11, 15, 19, 23, 27, 31],
        },
        PinFunction {
            peripheral: "PWM",
            signal: "CH0",
            pins: &[0, 4, 8, 12, 16, 20, 24, 28, 32],
        },
        PinFunction {
            peripheral: "PWM",
            signal: "CH1",
            pins: &[1, 5, 9, 13, 17, 21, 25, 29, 33],
        },
        PinFunction {
            peripheral: "PWM",
            signal: "CH2",
            pins: &[2, 6, 10, 14, 18, 22, 26, 30, 34],
        },
        PinFunction {
            peripheral: "PWM",
            signal: "CH3",
            pins: &[3, 7, 11, 15, 19, 23, 27, 31],
        },
        PinFunction {
            peripheral: "IRRX",
            signal: "IN",
            pins: &[9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23],
        },
        PinFunction {
            peripheral: "I2S",
            signal: "BCLK",
            pins: &[0, 4, 8, 12, 16, 20, 24, 28, 32],
        },
        PinFunction {
            peripheral: "I2S",
            signal: "FS",
            pins: &[1, 5, 9, 13, 17, 21, 25, 29, 33],
        },
        PinFunction {
            peripheral: "I2S",
            signal: "DI",
            pins: &[2, 6, 10, 14, 18, 22, 26, 30, 34],
        },
        PinFunction {
            peripheral: "I2S",
            signal: "DO",
            pins: &[3, 7, 11, 15, 19, 23, 27, 31],
        },
        PinFunction {
            peripheral: "DBI",
            signal: "SCL",
            pins: &[4, 8, 12],
        },
        PinFunction {
            peripheral: "DBI",
            signal: "CS",
            pins: &[5, 9, 13],
        },
        PinFunction {
            peripheral: "DBI",
            signal: "SDA",
            pins: &[6, 10, 14],
        },
        PinFunction {
            peripheral: "DBI",
            signal: "DC",
            pins: &[7, 11, 15],
        },
        PinFunction {
            peripheral: "PDM",
            signal: "CLK",
            pins: &[20, 26],
        },
        PinFunction {
            peripheral: "PDM",
            signal: "DATA",
            pins: &[21, 25],
        },
        PinFunction {
            peripheral: "AUADC",
            signal: "CH0",
            pins: &[20],
        },
        PinFunction {
            peripheral: "AUADC",
            signal: "CH4",
            pins: &[27],
        },
        PinFunction {
            peripheral: "AUADC",
            signal: "CH7",
            pins: &[30],
        },
    ],
    peripherals: &[
        Peripheral {
            name: "GLB",
            address: 0x20000000,
            kind: "glb",
            version: "v2",
            block: "Glb",
            interrupts: &[],
        },
        Peripheral {
            name: "HBN",
            address: 0x2000f000,
            kind: "hbn",
            version: "v2",
            block: "Hbn",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "OUT0",
                    interrupt: "HBN_OUT0",
                },
                PeripheralInterrupt {
                    signal: "OUT1",
                    interrupt: "HBN_OUT1",
                },
            ],
        },
        Peripheral {
            name: "MCU_MISC",
            address: 0x20009000,
            kind: "mcu_misc",
            version: "v2",
            block: "McuMisc",
            interrupts: &[],
        },
        Peripheral {
            name: "CCI",
            address: 0x20008000,
            kind: "cci",
            version: "v2",
            block: "Cci",
            interrupts: &[],
        },
        Peripheral {
            name: "UART0",
            address: 0x2000a000,
            kind: "uart",
            version: "v2",
            block: "Uart",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "UART0",
                },
            ],
        },
        Peripheral {
            name: "UART1",
            address: 0x2000a100,
            kind: "uart",
            version: "v2",
            block: "Uart",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "UART1",
                },
            ],
        },
        Peripheral {
            name: "SPI0",
            address: 0x2000a200,
            kind: "spi",
            version: "v2",
            block: "Spi",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "SPI0",
                },
            ],
        },
        Peripheral {
            name: "I2C0",
            address: 0x2000a300,
            kind: "i2c",
            version: "v2",
            block: "I2c",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "I2C0",
                },
            ],
        },
        Peripheral {
            name: "I2C1",
            address: 0x2000a900,
            kind: "i2c",
            version: "v2",
            block: "I2c",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "I2C1",
                },
            ],
        },
        Peripheral {
            name: "DMA0",
            address: 0x2000c000,
            kind: "dma",
            version: "v2",
            block: "Dma",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "ALL",
                    interrupt: "DMA0_ALL",
                },
            ],
        },
        Peripheral {
            name: "PWM0",
            address: 0x2000a400,
            kind: "pwm",
            version: "v2",
            block: "Pwm",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "PWM",
                },
            ],
        },
        Peripheral {
            name: "GPADC",
            address: 0x2000f90c,
            kind: "gpadc",
            version: "v2",
            block: "Gpadc",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "GPADC_DMA",
                },
            ],
        },
        Peripheral {
            name: "GPIP",
            address: 0x20002000,
            kind: "gpip",
            version: "v2",
            block: "Gpip",
            interrupts: &[],
        },
        Peripheral {
            name: "PDS",
            address: 0x2000e000,
            kind: "pds",
            version: "v2",
            block: "Pds",
            interrupts: &[],
        },
        Peripheral {
            name: "USB",
            address: 0x20072000,
            kind: "usb",
            version: "v2",
            block: "Usb",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "USB",
                },
            ],
        },
        Peripheral {
            name: "SEC_ENG",
            address: 0x20004000,
            kind: "sec_eng",
            version: "v2",
            block: "SecEng",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "ID0",
                    interrupt: "SEC_ENG_ID0",
                },
            ],
        },
        Peripheral {
            name: "TIMER0",
            address: 0x2000a500,
            kind: "timer",
            version: "v2",
            block: "Timer",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "CH0",
                    interrupt: "TIMER0_CH0",
                },
                PeripheralInterrupt {
                    signal: "CH1",
                    interrupt: "TIMER0_CH1",
                },
                PeripheralInterrupt {
                    signal: "WDT",
                    interrupt: "TIMER0_WDT",
                },
            ],
        },
        Peripheral {
            name: "EFUSE",
            address: 0x20056000,
            kind: "ef_data",
            version: "v2",
            block: "EfData",
            interrupts: &[],
        },
        Peripheral {
            name: "CKS",
            address: 0x2000a700,
            kind: "cks",
            version: "v2",
            block: "Cks",
            interrupts: &[],
        },
        Peripheral {
            name: "IR",
            address: 0x2000a600,
            kind: "ir",
            version: "v2",
            block: "Ir",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "RX",
                    interrupt: "IRRX",
                },
            ],
        },
        Peripheral {
            name: "I2S",
            address: 0x2000ab00,
            kind: "i2s",
            version: "v2",
            block: "I2s",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "I2S",
                },
            ],
        },
        Peripheral {
            name: "AUDAC",
            address: 0x20055000,
            kind: "audac",
            version: "v2",
            block: "Audac",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "AUDIO",
                },
            ],
        },
        Peripheral {
            name: "AUADC",
            address: 0x2000ac00,
            kind: "auadc",
            version: "v2",
            block: "Auadc",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "AUPDM",
                },
            ],
        },
        Peripheral {
            name: "DBI",
            address: 0x2000a800,
            kind: "dbi",
            version: "v2",
            block: "Dbi",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "DBI",
                },
            ],
        },
        Peripheral {
            name: "MJPEG",
            address: 0x20059000,
            kind: "mjpeg",
            version: "v2",
            block: "Mjpeg",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "MJPEG",
                },
            ],
        },
        Peripheral {
            name: "SDH",
            address: 0x20060000,
            kind: "sdh",
            version: "v2",
            block: "Sdh",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "SDH",
                },
            ],
        },
        Peripheral {
            name: "M154",
            address: 0x2c000000,
            kind: "m154",
            version: "v2",
            block: "M154",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "M154_INT",
                },
            ],
        },
        Peripheral {
            name: "WIFI",
            address: 0x24b00000,
            kind: "wifi",
            version: "v2",
            block: "Wifi",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "WIFI",
                },
            ],
        },
        Peripheral {
            name: "BLE",
            address: 0x28000000,
            kind: "ble",
            version: "v2",
            block: "Ble",
            interrupts: &[
                PeripheralInterrupt {
                    signal: "DM",
                    interrupt: "DM",
                },
                PeripheralInterrupt {
                    signal: "GLOBAL",
                    interrupt: "BLE",
                },
            ],
        },
    ],
};
